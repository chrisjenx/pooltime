package dev.pooltime.ui.screens.board

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Send
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import dev.pooltime.core.board.quoted
import dev.pooltime.core.lists.OwnerList
import dev.pooltime.core.lists.Place
import dev.pooltime.core.lists.Told
import dev.pooltime.core.lists.Wanted
import dev.pooltime.core.markdown.withoutMarks
import dev.pooltime.core.notify.nameOf
import dev.pooltime.core.notify.waitsFor
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.sessions.age
import dev.pooltime.core.vm.AssistantUi
import dev.pooltime.core.vm.AssistantViewModel
import dev.pooltime.core.vm.BoardItem
import dev.pooltime.core.vm.BoardUi
import dev.pooltime.core.vm.Stand
import dev.pooltime.ui.components.ComposerFocus
import dev.pooltime.ui.components.barHeight
import dev.pooltime.ui.components.composerFocus
import dev.pooltime.ui.components.windowShare
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Spacing

/** Test tags of an assistant's page, of what was asked for on it, and of the field under it. */
const val ASSISTANT_PAGE = "assistant-page"
const val TELL_FIELD = "assistant-tell"
const val TOLD = "assistant-told"
fun wantedTag(id: String) = "wanted:$id"

/** So many of its questions stand on its page; the others are a tap away. */
private const val ASKS_SHOWN = 3

/** A group of what was asked for, by where it stands. */
private class Stage(val name: String, val of: List<Wanted>, val still: Boolean = false)

/** What is under way: first what stands still, then by the project's stages; in each the longest unchanged first. */
private fun stages(l: OwnerList): List<Stage> {
    val work = l.inWork
    val still = work.filter { it.place == Place.Still }
    val by = work.filter { it.place != Place.Still }.groupBy { it.stage }
    return buildList {
        add(Stage("Stands still", still, still = true))
        add(Stage("Waits for you", l.at(Place.Waits)))
        by.forEach { (name, of) -> add(Stage(name.ifEmpty { "Under way" }.replaceFirstChar { it.uppercase() }, of)) }
    }.filter { it.of.isNotEmpty() }.map { s -> Stage(s.name, s.of.sortedBy { it.since }, s.still) }
}

/** What an assistant asks its owner, then what they asked for and how far each thing is. */
@Composable
internal fun AssistantPage(ui: AssistantUi, onSelect: (String) -> Unit, onAbout: (String) -> Unit, onOpenChat: () -> Unit, onOpenSession: (String) -> Unit, modifier: Modifier = Modifier) {
    val l = ui.shown?.list ?: return
    val now = rememberNow(false)
    var open by rememberSaveable { mutableStateOf<String?>(null) }
    var unstarted by rememberSaveable { mutableStateOf(false) }
    var done by rememberSaveable { mutableStateOf(false) }
    var others by rememberSaveable { mutableStateOf(false) }
    val stages = remember(l) { stages(l) }
    val waiting = remember(l) { l.at(Place.NotStarted).sortedBy { it.since } }
    val over = remember(l) { l.at(Place.Done).sortedByDescending { it.since } }
    LazyColumn(modifier.fillMaxSize().testTag(ASSISTANT_PAGE)) {
        items(ui.own.take(ASKS_SHOWN), key = { "ask:${it.id}" }) { AskRow(it, now) { onSelect(it.id) } }
        ui.own.drop(ASKS_SHOWN).let { more ->
            if (more.isNotEmpty()) item(key = "more") {
                val color = LocalStatusColors.current.needsInput
                Link(if (more.size == 1) "1 more question" else "${more.size} more questions", color, Modifier.padding(start = 24.dp)) { onSelect(more.first().id) }
                HorizontalDivider(Modifier.padding(start = 40.dp), color = MaterialTheme.colorScheme.outlineVariant)
            }
        }
        // Each opens here where it can be answered here, else in its session.
        items(if (others) ui.others else ui.others.take(ASKS_SHOWN), key = { "other:${it.sessionId}" }) { s -> OtherRow(s, now, opens = s.sessionId in ui.opens) { ui.opens[s.sessionId]?.let(onSelect) ?: onOpenSession(s.sessionId) } }
        (ui.others.size - ASKS_SHOWN).let { more ->
            if (more > 0 && !others) item(key = "more others") {
                Link(if (more == 1) "1 more session waits" else "$more more sessions wait", LocalStatusColors.current.needsInput, Modifier.padding(start = 24.dp), Icons.Default.KeyboardArrowDown) { others = true }
                HorizontalDivider(Modifier.padding(start = 40.dp), color = MaterialTheme.colorScheme.outlineVariant)
            }
        }
        if (l.unread > 0) item(key = "unread") { UnreadLine(l.unread, onOpenChat) }
        if (stages.isEmpty() && waiting.isEmpty() && over.isEmpty()) {
            item(key = "nothing") {
                Text("Nothing asked for yet. Tell ${l.title} what you want.", Modifier.padding(horizontal = Spacing.edge, vertical = Spacing.l), style = MaterialTheme.typography.bodyLarge, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            return@LazyColumn
        }
        item(key = "asked") {
            Text(
                "What you asked for", Modifier.padding(horizontal = Spacing.edge).padding(top = if (ui.own.isEmpty() && ui.others.isEmpty()) Spacing.s else Spacing.l, bottom = Spacing.xs).semantics { heading() },
                style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold,
            )
        }
        fun rows(of: List<Wanted>, still: Boolean = false) = things(of, l, ui, now, open, still, { open = if (open == it) null else it }, onAbout, onOpenSession)
        stages.forEachIndexed { i, s ->
            item(key = "stage:$i") {
                Text(s.name, Modifier.padding(horizontal = Spacing.edge).padding(top = Spacing.m, bottom = Spacing.xxs).semantics { heading() }, style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            rows(s.of, s.still)
        }
        if (waiting.isNotEmpty()) {
            item(key = "waiting") { Fold("Not started", waiting.size, unstarted) { unstarted = !unstarted } }
            if (unstarted) rows(waiting)
        }
        if (over.isNotEmpty()) {
            item(key = "over") { Fold("Done", over.size, done) { done = !done } }
            if (done) rows(over)
        }
        item(key = "end") { Spacer(Modifier.size(Spacing.l)) }
    }
}

private fun LazyListScope.things(of: List<Wanted>, l: OwnerList, ui: AssistantUi, now: Long, open: String?, still: Boolean, onOpen: (String) -> Unit, onAbout: (String) -> Unit, onOpenSession: (String) -> Unit) {
    items(of, key = { "wanted:${it.id}" }) { w -> Thing(w, l.parts(w.id), ui.board.sessions, now, open == w.id, still, { onOpen(w.id) }, { onAbout(w.id) }, onOpenSession) }
}

@Composable
private fun AskRow(item: BoardItem, now: Long, onClick: () -> Unit) {
    val line = with(LocalDensity.current) { MaterialTheme.typography.bodyLarge.lineHeight.toDp() }
    Column(Modifier.clickable(role = Role.Button, onClick = onClick)) {
        Row(Modifier.padding(horizontal = Spacing.edge, vertical = 12.dp)) {
            Box(Modifier.padding(top = ((line - 12.dp) / 2).coerceAtLeast(0.dp)).size(12.dp).clip(CircleShape).background(LocalStatusColors.current.needsInput))
            Spacer(Modifier.width(Spacing.m))
            Column(Modifier.weight(1f)) {
                Text(remember(item.asked) { withoutMarks(item.asked) }, style = MaterialTheme.typography.bodyLarge, fontWeight = FontWeight.Medium, maxLines = 3, overflow = TextOverflow.Ellipsis)
                item.answer?.why?.let { Text("Not sent: $it", style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.error) }
            }
            Age(age(now, item.question?.at))
        }
        HorizontalDivider(Modifier.padding(start = 40.dp), color = MaterialTheme.colorScheme.outlineVariant)
    }
}

/** What a session the assistant looks after waits for, which only its owner can settle. [opens]: on this screen. */
@Composable
private fun OtherRow(s: FleetSession, now: Long, opens: Boolean, onClick: () -> Unit) {
    val line = with(LocalDensity.current) { MaterialTheme.typography.bodyLarge.lineHeight.toDp() }
    val asks = remember(s) { withoutMarks(waitsFor(s)) }
    Column(Modifier.clickable(role = Role.Button, onClick = onClick)) {
        Row(Modifier.padding(horizontal = Spacing.edge, vertical = 12.dp)) {
            Box(Modifier.padding(top = ((line - 12.dp) / 2).coerceAtLeast(0.dp)).size(12.dp).clip(CircleShape).background(LocalStatusColors.current.needsInput))
            Spacer(Modifier.width(Spacing.m))
            Column(Modifier.weight(1f)) {
                Text(asks, style = MaterialTheme.typography.bodyLarge, fontWeight = FontWeight.Medium, maxLines = 3, overflow = TextOverflow.Ellipsis)
                Text(if (opens) "${nameOf(s)} asks" else "Opens the session ${nameOf(s)}", style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 2, overflow = TextOverflow.Ellipsis)
            }
            Age(age(now, s.alertsWith?.since))
        }
        HorizontalDivider(Modifier.padding(start = 40.dp), color = MaterialTheme.colorScheme.outlineVariant)
    }
}

@Composable
private fun Age(text: String) = Text(text, Modifier.padding(start = Spacing.m, top = 3.dp), style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1)

/** Something the owner asked for; [open]: with their words, its parts and where to go from it. */
@Composable
private fun Thing(w: Wanted, parts: List<Wanted>, sessions: Set<String>, now: Long, open: Boolean, still: Boolean, onClick: () -> Unit, onAbout: () -> Unit, onOpenSession: (String) -> Unit) {
    val c = MaterialTheme.colorScheme
    Column(Modifier.background(if (open) c.surfaceContainerLowest else Color.Transparent).testTag(wantedTag(w.id))) {
        Column(Modifier.fillMaxWidth().clickable(onClickLabel = if (open) "Show less" else "Show more", role = Role.Button, onClick = onClick).padding(horizontal = Spacing.edge, vertical = 10.dp)) {
            Row {
                Text(w.title, Modifier.weight(1f), style = MaterialTheme.typography.bodyLarge, fontWeight = FontWeight.Medium)
                Age(age(now, w.since.takeIf { it > 0 }))
            }
            if (w.line.isNotEmpty()) Text(w.line, style = MaterialTheme.typography.bodyMedium, color = if (still) c.onSurface else c.onSurfaceVariant)
        }
        HorizontalDivider(Modifier.padding(start = Spacing.edge), color = c.outlineVariant)
        if (!open) return@Column
        Column(Modifier.padding(horizontal = Spacing.edge, vertical = Spacing.m), verticalArrangement = Arrangement.spacedBy(Spacing.m)) {
            if (w.words.isNotBlank()) Column {
                Label("You said", Modifier.padding(bottom = Spacing.xs))
                Quote(w.words)
            }
            val (done, left) = parts.partition { it.place == Place.Done }
            Parts("Done", done)
            Parts("Left", left)
        }
        HorizontalDivider(Modifier.padding(start = Spacing.edge), color = c.outlineVariant)
        Link("Say something about this", c.primary, onClick = onAbout)
        for (s in w.who.filter { it.session in sessions }) {
            HorizontalDivider(Modifier.padding(start = Spacing.edge), color = c.outlineVariant)
            Link("Open its session: ${s.name}", c.primary) { onOpenSession(s.session) }
        }
        HorizontalDivider(color = c.outlineVariant)
    }
}

@Composable
private fun Parts(name: String, of: List<Wanted>) {
    if (of.isEmpty()) return
    Column {
        Label(name)
        Text(of.joinToString(", ") { it.title }, style = MaterialTheme.typography.bodyMedium)
    }
}

@Composable
private fun Link(text: String, color: Color, modifier: Modifier = Modifier, icon: ImageVector = Icons.Default.KeyboardArrowRight, onClick: () -> Unit) =
    Row(Modifier.fillMaxWidth().clickable(role = Role.Button, onClick = onClick).heightIn(min = 48.dp).then(modifier).padding(horizontal = Spacing.edge, vertical = Spacing.s), verticalAlignment = Alignment.CenterVertically) {
        Text(text, Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.Medium, color = color)
        Icon(icon, null, Modifier.size(20.dp), tint = color)
    }

/** What isn't under way, counted until it is opened. */
@Composable
private fun Fold(name: String, n: Int, open: Boolean, onClick: () -> Unit) {
    val c = MaterialTheme.colorScheme
    Row(
        Modifier.fillMaxWidth().clickable(role = Role.Button, onClick = onClick).semantics { stateDescription = if (open) "open" else "closed" }.heightIn(min = 48.dp).padding(horizontal = Spacing.edge, vertical = Spacing.m),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(name, style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.Medium)
        Text("$n", Modifier.weight(1f).padding(start = Spacing.s), style = MaterialTheme.typography.bodyMedium, color = c.onSurfaceVariant)
        Icon(Icons.Default.KeyboardArrowDown, null, Modifier.size(20.dp).rotate(if (open) 180f else 0f), tint = c.onSurfaceVariant)
    }
    HorizontalDivider(Modifier.padding(start = Spacing.edge), color = c.outlineVariant)
}

/**
 * Under an assistant's page: a field for whatever its owner wants of it ([about] one thing, where they
 * said so there), what became of what they said last, and an answer that can still be taken back.
 */
@Composable
internal fun TellBar(ui: AssistantUi, vm: AssistantViewModel, about: MutableState<String?>, focus: ComposerFocus, actions: AnswerActions, modifier: Modifier = Modifier, /** They don't stand beside it. */ news: Boolean = true) {
    val a = ui.shown ?: return
    val c = MaterialTheme.colorScheme
    Column(modifier.fillMaxWidth()) {
        if (news) NewsBars(ui.board, actions, heldOnly = ui.board.notice == null)
        OfflineStrip(ui)
        Surface(color = c.surfaceContainerLowest) {
            Column(Modifier.windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal + WindowInsetsSides.Bottom))) {
                HorizontalDivider(color = c.outlineVariant)
                ToldLine(ui, vm) { about.value = it }
                val of = about.value?.let { id -> a.list.wanted.firstOrNull { it.id == id } }
                if (of != null) Row(Modifier.fillMaxWidth().padding(start = Spacing.edge), verticalAlignment = Alignment.CenterVertically) {
                    Text("About: ${of.title}", Modifier.weight(1f), style = MaterialTheme.typography.labelLarge, color = c.primary, maxLines = 2, overflow = TextOverflow.Ellipsis)
                    IconButton(onClick = { about.value = null }) { Icon(Icons.Default.Close, "Not about this", Modifier.size(18.dp)) }
                }
                Field(a.list.id, a.list.title, ui.put, vm, focus) { words -> vm.tell(a.list.id, words, of?.id).also { if (it) about.value = null } }
            }
        }
    }
}

/** Without a connection: that nothing is lost. */
@Composable
internal fun OfflineStrip(ui: AssistantUi) {
    if (ui.offline) Text(
        "No connection. What you write or answer is kept and goes out when it is back.",
        Modifier.fillMaxWidth().background(MaterialTheme.colorScheme.surfaceContainerHigh).padding(horizontal = Spacing.edge, vertical = Spacing.s).semantics { liveRegion = LiveRegionMode.Polite },
        style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant,
    )
}

@Composable
private fun Field(list: String, name: String, put: Int, vm: AssistantViewModel, focus: ComposerFocus, onSend: (String) -> Boolean) {
    val c = MaterialTheme.colorScheme
    var text by rememberSaveable(stateSaver = TextFieldValue.Saver) { mutableStateOf(vm.message(list).let { TextFieldValue(it, TextRange(it.length)) }) }
    // Words that were put there from somewhere else.
    LaunchedEffect(put) { if (put > 0) text = vm.message(list).let { TextFieldValue(it, TextRange(it.length)) } }
    Row(Modifier.fillMaxWidth().padding(start = Spacing.edge, end = Spacing.s), verticalAlignment = Alignment.Bottom) {
        BasicTextField(
            value = text,
            onValueChange = {
                if (it.text != text.text) vm.typeMessage(list, it.text)
                text = it
            },
            textStyle = MaterialTheme.typography.bodyLarge.copy(color = c.onSurface),
            cursorBrush = SolidColor(c.primary),
            keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Sentences),
            modifier = Modifier.weight(1f).heightIn(min = 56.dp, max = windowShare(0.35f, max = Dp.Infinity, min = 72.dp)).composerFocus(focus).testTag(TELL_FIELD),
            decorationBox = { inner ->
                Box(Modifier.padding(end = Spacing.m).padding(vertical = Spacing.l), contentAlignment = Alignment.CenterStart) {
                    if (text.text.isEmpty()) Text("Tell $name what you want…", style = MaterialTheme.typography.bodyLarge, color = c.onSurfaceVariant)
                    inner()
                }
            },
        )
        FilledIconButton(
            onClick = {
                if (onSend(text.text)) {
                    text = TextFieldValue()
                    focus.release()
                }
            },
            enabled = text.text.isNotBlank(),
            colors = IconButtonDefaults.filledIconButtonColors(disabledContainerColor = c.surfaceContainerHigh, disabledContentColor = c.onSurfaceVariant.copy(alpha = 0.6f)),
            modifier = Modifier.padding(vertical = Spacing.s).size(40.dp),
        ) { Icon(Icons.Default.Send, "Send", Modifier.size(20.dp)) }
    }
}

/** What they said last, as soon as they sent it, and how it stands. */
@Composable
private fun ToldLine(ui: AssistantUi, vm: AssistantViewModel, onAbout: (String?) -> Unit) {
    val name = ui.shown?.list?.title.orEmpty()
    // What needs them first.
    val t: Told? = ui.told.firstOrNull { it.why != null } ?: ui.told.lastOrNull()
    val text = t?.text ?: ui.sent ?: return
    val many = ui.told.count { it.why == null }
    val how = when {
        t == null -> "$name has it"
        t.why != null -> "Not sent: ${t.why}"
        ui.offline -> if (many > 1) "This and ${many - 1} more go out when the connection is back" else "Goes out when the connection is back"
        else -> "On its way to $name"
    }
    Column(Modifier.fillMaxWidth().padding(horizontal = Spacing.edge).padding(top = Spacing.s).testTag(TOLD).semantics { liveRegion = LiveRegionMode.Polite }) {
        Text(quoted(text, 200), style = MaterialTheme.typography.bodyMedium, maxLines = 2, overflow = TextOverflow.Ellipsis)
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text(how, Modifier.weight(1f), style = MaterialTheme.typography.labelMedium, color = if (t?.why != null) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant)
            if (t?.why != null) {
                TextButton(onClick = {
                    // What is in the field already stays about what it is about.
                    val empty = vm.message(t.list).isBlank()
                    vm.untell(t)
                    if (empty) onAbout(t.about)
                }) { Text("Edit", maxLines = 1) }
                TextButton(onClick = { vm.tellAgain(t) }) { Text("Try again", maxLines = 1) }
            }
        }
    }
}

/** Over the open question on a wide window: its place among all, whose it is, and the way to its neighbours. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun QuestionBar(ui: BoardUi, item: BoardItem, now: Long, brief: Boolean, onOpenSession: (String) -> Unit, onStep: (Int) -> Unit) = TopAppBar(
    title = {
        Column {
            Text(if (item.stand == Stand.Asks) "Question ${placeOf(ui, item)}" else placeOf(ui, item), maxLines = 1)
            if (!brief) AskerLine(ui, item, now, onOpenSession, room = 0.dp)
        }
    },
    actions = { Steps(ui, item, onStep) },
    expandedHeight = barHeight(lines = if (brief) 1 else 2, compact = brief),
    colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
)
