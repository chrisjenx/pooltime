package dev.pooltime.ui.screens.setup

import androidx.compose.foundation.background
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
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowBack
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleStartEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.pooltime.core.lists.Level
import dev.pooltime.core.lists.Lists
import dev.pooltime.core.lists.Pick
import dev.pooltime.core.lists.Says
import dev.pooltime.core.lists.SetUp
import dev.pooltime.core.lists.SetUpPage
import dev.pooltime.core.lists.SetUpState
import dev.pooltime.core.lists.SetUps
import dev.pooltime.core.lists.SetUpsState
import dev.pooltime.core.lists.SettingUp
import dev.pooltime.core.lists.Watched
import dev.pooltime.core.lists.reason
import dev.pooltime.core.push.PushRegistrar
import dev.pooltime.core.notify.WaitingNotifications
import dev.pooltime.core.push.PushStatus
import dev.pooltime.ui.components.BarTitle
import dev.pooltime.ui.components.Gap
import dev.pooltime.ui.components.barHeight
import dev.pooltime.ui.components.rememberHaptics
import dev.pooltime.ui.screens.board.rememberNow
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Spacing
import kotlinx.coroutines.launch
import org.koin.compose.koinInject

/** Test tags of the page to approve. */
const val SET_UP_PAGE = "set-up-page"
const val APPROVE = "set-up-approve"
const val WRONG_FIELD = "set-up-wrong"
const val LEVELS = "set-up-levels"
fun areaTag(area: String) = "set-up-area:$area"
fun levelTag(level: String) = "set-up-level:$level"

/** An assistant that isn't approved yet: that it reads, its page to approve, or why there is none. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SetUpPageScreen(up: SettingUp, onBack: () -> Unit, /** It is started again: its session goes. */ onAgain: () -> Unit, /** It is being stopped: its list goes. */ onStop: () -> Unit) {
    val ups = koinInject<SetUps>()
    val lists = koinInject<Lists>()
    val state by ups.state.collectAsStateWithLifecycle()
    DisposableEffect(lists) {
        lists.watch(list = true)
        onDispose { lists.unwatch(list = true) }
    }
    // No alert for the page that is on the screen.
    val waiting = koinInject<WaitingNotifications>()
    LifecycleStartEffect(up.id) {
        waiting.viewing = up.id
        onStopOrDispose { if (waiting.viewing == up.id) waiting.viewing = null }
    }
    val list = up.list.id
    val saying = state.saying[list]
    val page = up.setUp.page
    val reading = rememberReading(page)
    var menu by remember { mutableStateOf(false) }
    var stops by rememberSaveable { mutableStateOf(false) }
    var wrong by rememberSaveable { mutableStateOf(false) }
    var area by rememberSaveable(page) { mutableStateOf<String?>(null) }
    // What something stands over isn't read.
    val covered = menu || stops || wrong || area != null
    val changed = page != null && state.changed(list, page)
    if (page != null) {
        if (list !in state.reads) LaunchedEffect(page) { ups.reads(list, page) }
        LaunchedEffect(reading, page, covered, changed) {
            if (covered || changed) return@LaunchedEffect
            reading.untilRead()
            ups.saw(list, page)
        }
    }
    Scaffold(
        modifier = Modifier.testTag(SET_UP_PAGE),
        topBar = {
            TopAppBar(
                title = {
                    if (page != null) BarTitle("Assistant for ${up.list.title}", "Nothing starts until you approve", LocalStatusColors.current.needsInput, subtitleLines = 2)
                    else BarTitle("Assistant for ${up.list.title}", up.session?.machine?.ifBlank { null }?.let { "On $it" })
                },
                navigationIcon = { IconButton(onClick = onBack) { Icon(Icons.Default.ArrowBack, "Back") } },
                actions = {
                    IconButton(onClick = { menu = true }) { Icon(Icons.Default.MoreVert, "Actions") }
                    DropdownMenu(menu, { menu = false }) {
                        DropdownMenuItem(text = { Text("Stop setting it up") }, enabled = saying == null, onClick = {
                            menu = false
                            stops = true
                        })
                    }
                },
                // In large text what holds until the yes needs two lines.
                expandedHeight = barHeight(lines = if (page != null && LocalDensity.current.fontScale > 1.3f) 3 else 2),
                colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
            )
        },
        bottomBar = {
            if (page != null) PageAnswers(list, page, state, ups, reading, covered) { wrong = true }
            else if (up.setUp.state == SetUpState.Failed) Answers {
                Button(onClick = { if (ups.again(up)) onAgain() }, Modifier.fillMaxWidth().heightIn(min = 52.dp), enabled = saying == null) { Text("Start again") }
            }
        },
    ) { pad ->
        Page(reading, Modifier.padding(pad)) {
            if (page == null) (state.refused[list] ?: state.failed[up.list.project]?.let { if (it.unsure) "Nobody knows whether it started: ${it.why}." else "It didn't start: ${it.why}." })?.let {
                Heed(it, null)
                Gap(12)
            }
            when {
                page != null -> Proposed(list, up, page, state, ups, reading, area) { area = it }
                up.setUp.state == SetUpState.Reading -> Reads(up.setUp)
                up.setUp.state == SetUpState.Failed -> {
                    Heed("There is no page: ${up.setUp.why ?: "it ended too early"}.", null)
                    up.setUp.said?.let { YouWrote(it) }
                }
                else -> Heed("This page was written by a newer pooltime.", "Update the app to approve it.")
            }
        }
    }
    // Also over the reading that follows: what they type isn't lost to a page that changes.
    if (wrong && page != null) Wrong(state.pages[list]?.wrong.orEmpty(), { ups.type(list, it) }, onSend = {
        wrong = false
        ups.wrong(list)
    }) { wrong = false }
    if (stops) AlertDialog(
        onDismissRequest = { stops = false },
        title = { Text(if (up.setUp.state == SetUpState.Reading) "Stop reading ${up.list.title}?" else "Stop setting up the assistant for ${up.list.title}?") },
        text = { Text("What it read is dropped, and its row goes. Nothing in the repository was changed. You can set it up again at any time.") },
        confirmButton = {
            TextButton(onClick = {
                stops = false
                if (ups.stop(list)) onStop()
            }) { Text("Stop", color = MaterialTheme.colorScheme.error) }
        },
        dismissButton = { TextButton(onClick = { stops = false }) { Text(if (up.setUp.state == SetUpState.Reading) "Keep reading" else "Keep it") } },
    )
}

/** While it reads, with what was there when it looked. */
@Composable
private fun ColumnScope.Reads(s: SetUp) {
    val now = rememberNow(false)
    val push by koinInject<PushRegistrar>().status.collectAsStateWithLifecycle()
    val quiet = MaterialTheme.colorScheme.onSurfaceVariant
    Text(
        when {
            s.said != null -> "It corrects the page from what you wrote. That takes a few minutes."
            now - s.since > LONG_MS && s.since > 0 -> "It only reads, and takes longer than usual: at 15 minutes it ends by itself, and you can start it again."
            else -> "It only reads, for a few minutes. Then you get one page to approve."
        },
        style = MaterialTheme.typography.bodyLarge,
    )
    s.said?.let { YouWrote(it) }
    s.why?.let {
        Gap(12)
        Heed("It waits: $it.", null)
    }
    Gap(20)
    if (s.said == null) {
        fun count(n: Long, one: String) = if (n == 1L) "1 $one" else "$n ${one}s"
        val l = s.looked
        Looks("How work gets done here", "reading its files", done = false)
        Looks("Issues and pull requests", if (l == null) "" else if (l.github) "${count(l.issues, "issue")} and ${count(l.pulls, "pull request")} open" else "GitHub can't be read: it goes on without", done = l != null, bad = l?.github == false)
        Looks("Your sessions here", l?.let { count(it.sessions, "session") }.orEmpty(), done = l != null)
        Gap(20)
    }
    Text(
        "You can leave: it goes on. Its row on top of your sessions says when the page is ready" + if (push is PushStatus.Registered) ", and you get a notification." else ".",
        style = MaterialTheme.typography.bodyMedium, color = quiet,
    )
}

@Composable
private fun Looks(name: String, says: String, done: Boolean, bad: Boolean = false) = Row(Modifier.padding(vertical = Spacing.s)) {
    val c = LocalStatusColors.current
    Box(Modifier.size(24.dp), contentAlignment = Alignment.Center) {
        when {
            bad -> Icon(Icons.Default.Warning, null, Modifier.size(20.dp), tint = c.needsInput)
            done -> Icon(Icons.Default.Check, null, Modifier.size(20.dp), tint = c.done)
            says.isNotEmpty() -> CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
            else -> Box(Modifier.size(8.dp).background(MaterialTheme.colorScheme.outline, CircleShape))
        }
    }
    Spacer(Modifier.width(Spacing.m))
    Column {
        Text(name, style = MaterialTheme.typography.bodyLarge)
        if (says.isNotEmpty()) Text(sentence(says), style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

@Composable
private fun YouWrote(text: String) = Text("You wrote: “$text”", Modifier.padding(top = Spacing.m), style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)

@Composable
private fun ColumnScope.Proposed(list: String, up: SettingUp, page: SetUpPage, state: SetUpsState, ups: SetUps, reading: Reading, open: String?, onArea: (String?) -> Unit) {
    val quiet = MaterialTheme.colorScheme.onSurfaceVariant
    Part("How work gets done here") {
        Text(
            buildAnnotatedString {
                page.steps.forEachIndexed { i, s ->
                    if (i > 0) withStyle(SpanStyle(color = quiet)) { append(" → ") }
                    append(s.name)
                    if (s.beside.isNotEmpty()) withStyle(SpanStyle(color = quiet)) { append(" (${s.beside})") }
                }
            },
            Modifier.padding(vertical = Spacing.xs), style = MaterialTheme.typography.bodyLarge,
        )
        Quiet(sentence(page.how))
        Quiet(page.checked)
    }
    Part("How much it decides by itself") {
        Quiet("When two of these apply, the stricter counts")
        Gap(4)
        for (p in page.picks) {
            HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
            val (level, changed) = state.level(list, p)
            AreaRow(p, level, changed, enabled = list !in state.saying, if (p == page.picks.last()) reading.last else Modifier) { onArea(p.area.id) }
        }
    }
    if (page.found.isNotEmpty()) Part("Found, and put on your list") {
        if (page.from.isNotEmpty()) Quiet(sentence(page.from))
        for (f in page.found) Row(Modifier.padding(top = Spacing.s)) {
            if (f.number.isNotEmpty()) Text(f.number, Modifier.padding(end = Spacing.m), style = MaterialTheme.typography.bodyLarge, color = quiet)
            Column {
                Text(f.title, style = MaterialTheme.typography.bodyLarge)
                if (f.words != f.title) Quiet(sentence(f.words))
            }
        }
    }
    if (page.watches.isNotEmpty() || page.leaves.isNotEmpty()) Part("Your sessions stay yours") {
        Sessions("It watches", page.watches, up.list.title, "What they ask you comes on its list too")
        Sessions("Leaves alone", page.leaves, up.list.title, null)
    }
    Gap(4)
    val pick = page.picks.firstOrNull { it.area.id == open }
    if (pick != null) Levels(pick, state.level(list, pick), { ups.set(list, pick, it) }) { onArea(null) }
}

@Composable
private fun Part(title: String, modifier: Modifier = Modifier, content: @Composable ColumnScope.() -> Unit) =
    Surface(modifier.padding(bottom = Spacing.m).fillMaxWidth(), shape = MaterialTheme.shapes.medium, color = MaterialTheme.colorScheme.surfaceContainer) {
        Column(Modifier.padding(horizontal = Spacing.l, vertical = Spacing.m)) {
            Text(title, Modifier.semantics { heading() }, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold)
            content()
        }
    }

@Composable
private fun Quiet(text: String) = Text(text, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)

/** An area with its level and what the assistant then does; a tap leads to its other levels. */
@Composable
private fun AreaRow(p: Pick, level: Level, changed: Boolean, enabled: Boolean, modifier: Modifier, onClick: () -> Unit) =
    Row(modifier.fillMaxWidth().clickable(enabled = enabled, onClickLabel = "Change the level", role = Role.Button, onClick = onClick).testTag(areaTag(p.area.id)).heightIn(min = 48.dp).padding(vertical = Spacing.s)) {
        Column(Modifier.weight(1f)) {
            FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                Text(p.area.name, Modifier.padding(end = Spacing.s), style = MaterialTheme.typography.bodyLarge)
                LevelName(level)
            }
            Quiet(sentence(level.brief))
            val suggests = p.suggests?.takeIf { it.dots > level.dots }
            if (changed) Text("You changed it, from “${p.level.name}”", style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.primary)
            else if (suggests != null) Quiet("✦ It suggests “${suggests.name}”")
        }
        Icon(Icons.Default.KeyboardArrowRight, null, Modifier.padding(start = Spacing.xs, top = 2.dp).size(20.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
    }

/** `●●○ ask about some`. */
@Composable
private fun LevelName(level: Level, strong: Boolean = false) = Row(verticalAlignment = Alignment.CenterVertically) {
    val c = MaterialTheme.colorScheme
    repeat(3) { Box(Modifier.padding(end = 3.dp).size(8.dp).clip(CircleShape).background(if (it < level.dots) c.onSurface else c.outline.copy(alpha = 0.6f))) }
    Text(level.name, Modifier.padding(start = Spacing.xs), style = MaterialTheme.typography.bodyMedium, fontWeight = if (strong) FontWeight.SemiBold else null, color = c.onSurface)
}

@Composable
private fun Sessions(label: String, all: List<Watched>, title: String, says: String?) {
    if (all.isEmpty()) return
    val same = says == null && all.all { it.why == all[0].why }
    fun name(w: Watched) = w.name.let { if (it.startsWith("$title:", ignoreCase = true)) it.drop(title.length + 1).trim().ifEmpty { w.name } else it } + if (!same && w.why.isNotEmpty()) " (${w.why})" else ""
    Column(Modifier.padding(top = Spacing.s)) {
        Text(label, style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.onSurfaceVariant)
        Text(all.joinToString(", ", transform = ::name), style = MaterialTheme.typography.bodyLarge)
        (says ?: all[0].why.takeIf { same })?.ifEmpty { null }?.let { Quiet(sentence(it)) }
    }
}

/** The levels of an area, each with what it lets the assistant do. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun Levels(p: Pick, now: Pair<Level, Boolean>, onSet: (Level) -> Unit, onClose: () -> Unit) {
    val haptics = rememberHaptics()
    val sheet = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    val scope = rememberCoroutineScope()
    val (level, changed) = now
    // A second tap on the row isn't one on a level.
    val ready = settled(p.area.id)
    val why = when {
        changed -> "You changed it here, from “${p.level.name}”."
        p.kept -> "You set it like this before."
        p.why.isNotEmpty() -> "Set from how you worked: ${reason(p.why)}."
        p.area.id == "cleanup" && level.id == "some" -> "Everybody starts here: what it started, it also clears away."
        else -> ""
    }
    // More money takes a limit, which comes later.
    val money = p.area.id == "money"
    val can = p.area.offered.filter { !money || it.id == p.level.id || it.dots <= (p.area.at(p.area.level)?.dots ?: 1) }
    ModalBottomSheet(onDismissRequest = onClose, sheetState = sheet, modifier = Modifier.testTag(LEVELS)) {
        Column(Modifier.verticalScroll(rememberScrollState()).navigationBarsPadding().padding(horizontal = Spacing.xl).padding(bottom = Spacing.xl)) {
            Text(p.area.name, Modifier.semantics { heading() }, style = MaterialTheme.typography.titleLarge)
            if (why.isNotEmpty()) Quiet(why)
            p.suggests?.takeIf { it.dots > level.dots }?.let { Quiet("✦ It suggests “${it.name}”.") }
            Gap(8)
            Column(Modifier.selectableGroup()) {
                for (l in can) Row(
                    Modifier.fillMaxWidth().selectable(l == level, enabled = ready, role = Role.RadioButton) {
                        if (l != level) haptics.confirm()
                        onSet(l)
                        scope.launch { sheet.hide() }.invokeOnCompletion { onClose() }
                    }.testTag(levelTag(l.id)).padding(vertical = Spacing.m),
                ) {
                    RadioButton(l == level, null, Modifier.padding(end = Spacing.m))
                    Column {
                        LevelName(l, strong = l == level)
                        Quiet(l.does)
                    }
                }
            }
            val note = if (money) "To let it spend, set a limit in pooltime view after you approve." else p.area.note
            if (note.isNotEmpty()) {
                Gap(8)
                Quiet(note)
            }
        }
    }
}

/** The two answers, which stay at the bottom. The yes is shut until all levels were on the screen. */
@Composable
private fun PageAnswers(list: String, page: SetUpPage, state: SetUpsState, ups: SetUps, reading: Reading, covered: Boolean, onWrong: () -> Unit) {
    val haptics = rememberHaptics()
    val scope = rememberCoroutineScope()
    val overlap = with(LocalDensity.current) { 48.dp.roundToPx() }
    val saying = state.saying[list]
    val seen = state.hasSeen(list, page)
    val changed = state.changed(list, page)
    // For just what they would say yes to, in their sight.
    val settled = settled(page, seen, changed, covered, state.pages[list]?.levels)
    val typed = state.pages[list]?.wrong.orEmpty()
    Answers {
        state.refused[list]?.let { Text(it, Modifier.padding(bottom = Spacing.s).semantics { liveRegion = LiveRegionMode.Polite }, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.error) }
        if (typed.isNotBlank() && saying == null) Text("You wrote that something is wrong. Send that, or clear it, before you approve.", Modifier.padding(bottom = Spacing.s), style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        if (changed) Text(if (list in state.corrects) "It corrected the page: read it again." else "The page changed: read it again.", Modifier.padding(bottom = Spacing.s).semantics { liveRegion = LiveRegionMode.Polite }, style = MaterialTheme.typography.bodyMedium, color = LocalStatusColors.current.needsInput)
        // In large text each has a line of its own.
        val wide = if (LocalDensity.current.fontScale > 1.3f) Modifier.fillMaxWidth() else Modifier
        FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween, verticalArrangement = Arrangement.spacedBy(Spacing.xs), itemVerticalAlignment = Alignment.CenterVertically) {
            TextButton(onClick = onWrong, wide, enabled = saying == null) { Text("Something is wrong…") }
            if (changed) Button(onClick = {
                haptics.tap()
                ups.reads(list, page)
            }, wide.heightIn(min = 48.dp).testTag(APPROVE)) { Text("Read it again") }
            else if (!seen) Button(onClick = {
                haptics.tap()
                scope.launch { reading.on(overlap) }
            }, wide.heightIn(min = 48.dp).testTag(APPROVE)) { Text("See all levels") }
            else Button(onClick = { if (ups.approve(list, page)) haptics.confirm() }, wide.heightIn(min = 48.dp).testTag(APPROVE), enabled = settled && saying == null && typed.isBlank()) {
                when (saying) {
                    Says.Yes -> Text("Starting…")
                    Says.Wrong -> Text("Sending…")
                    Says.Stop -> Text("Stopping…")
                    null -> Text("Approve and start")
                }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun Wrong(typed: String, onType: (String) -> Unit, onSend: () -> Unit, onClose: () -> Unit) {
    var text by rememberSaveable { mutableStateOf(typed) }
    ModalBottomSheet(onDismissRequest = onClose, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
        Column(Modifier.verticalScroll(rememberScrollState()).navigationBarsPadding().imePadding().padding(horizontal = Spacing.xl).padding(bottom = Spacing.l)) {
            Text("What is wrong?", style = MaterialTheme.typography.titleLarge)
            Quiet("The assistant corrects the page and shows it to you again.")
            OutlinedTextField(
                text, {
                    text = it
                    onType(it)
                },
                Modifier.fillMaxWidth().padding(vertical = Spacing.m).testTag(WRONG_FIELD), minLines = 3,
                label = { Text("In your own words") },
                keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Sentences),
            )
            Button(onSend, Modifier.fillMaxWidth().heightIn(min = 52.dp), enabled = text.isNotBlank()) { Text("Tell it") }
        }
    }
}

private const val LONG_MS = 10 * 60_000L
