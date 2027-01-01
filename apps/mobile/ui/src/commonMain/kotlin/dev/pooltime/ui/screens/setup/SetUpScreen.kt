package dev.pooltime.ui.screens.setup

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowDropDown
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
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
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.pooltime.core.lists.Begun
import dev.pooltime.core.lists.Checked
import dev.pooltime.core.lists.SetUpState
import dev.pooltime.core.lists.typedProject
import dev.pooltime.core.sessions.age
import dev.pooltime.core.sessions.humanDuration
import dev.pooltime.core.vm.RepoRow
import dev.pooltime.core.vm.SetUpUi
import dev.pooltime.core.vm.SetUpViewModel
import dev.pooltime.ui.components.Gap
import dev.pooltime.ui.components.rememberHaptics
import dev.pooltime.ui.components.scaffoldTopAndSides
import dev.pooltime.ui.screens.Picker
import dev.pooltime.ui.screens.PickerOption
import dev.pooltime.ui.screens.board.rememberNow
import dev.pooltime.ui.theme.Spacing
import kotlinx.coroutines.launch
import org.koin.compose.viewmodel.koinViewModel
import org.koin.core.parameter.parametersOf

/** Test tags: the start screen's button, and the field that leads to the repositories. */
const val START_READING = "set-up-start"
const val REPOSITORY = "set-up-repository"
const val REPOSITORY_FIND = "set-up-find"

/**
 * Setting up an assistant for [project], or one to choose: what it is, where it runs and what is
 * missing, with one button to start. Once it is there, [onOpen] takes its session.
 */
@Composable
fun SetUpScreen(project: String, profile: String, onClose: () -> Unit, onOpen: (session: String) -> Unit) {
    val vm: SetUpViewModel = koinViewModel(key = "set-up:$profile:$project") { parametersOf(project, profile) }
    val ui by vm.ui.collectAsStateWithLifecycle()
    DisposableEffect(vm) {
        vm.shown()
        onDispose { vm.left() }
    }
    val its = ui.its
    // The session of one that failed goes when it is started again.
    val session = ui.works?.ifEmpty { null } ?: its?.takeIf { ui.begun == null && it.setUp.state != SetUpState.Failed }?.id?.ifEmpty { null }
    LaunchedEffect(session) { session?.let(onOpen) }
    if (its != null && ui.begun == null) return SetUpPageScreen(its, onClose, onAgain = {}, onStop = onClose)
    Start(ui, vm, onClose)
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun Start(ui: SetUpUi, vm: SetUpViewModel, onClose: () -> Unit) {
    val c = ui.checked
    // What they say yes to is another: it has to be read anew.
    val reading = rememberReading(c, ui.begun == null)
    var read by remember(reading) { mutableStateOf(false) }
    LaunchedEffect(reading) {
        reading.untilRead()
        read = true
    }
    var choosing by rememberSaveable { mutableStateOf(false) }
    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("Set up an assistant") },
                navigationIcon = { IconButton(onClick = onClose) { Icon(Icons.Default.Close, "Close") } },
                colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
            )
        },
        bottomBar = { if (ui.begun == null) Buttons(ui, vm, reading, read) },
    ) { pad ->
        Page(reading, Modifier.padding(pad)) {
            Text(WHAT, style = MaterialTheme.typography.bodyLarge)
            Gap(16)
            Fields(ui, vm) { choosing = true }
            ui.begun?.let { Going(it) } ?: Says(ui, reading.last)
            Gap(16)
        }
    }
    if (choosing) Repositories(ui.repos, onPick = {
        choosing = false
        vm.pickProject(it)
    }, onDismiss = { choosing = false })
}

@Composable
private fun ColumnScope.Fields(ui: SetUpUi, vm: SetUpViewModel, onChoose: () -> Unit) {
    val c = ui.checked
    Field("Repository", ui.project ?: "Choose…", enabled = ui.begun == null, Modifier.testTag(REPOSITORY), onChoose)
    if (ui.project == null) return
    Gap(12)
    val machine = ui.begun?.machine?.ifEmpty { null } ?: c?.machine
    val where = machine ?: if (c != null) (if (c.stop?.what == "answer") "Not known" else "No machine for it") else if (ui.trouble != null) "Not known" else "Looking…"
    val machines = c?.machines.orEmpty()
    // Only where there is another.
    if (machines.size > 1 && ui.begun == null) Picker("Runs on", where, machines.map { (name, says) -> PickerOption(name, name, says) }, vm::pickMachine)
    else Field("Runs on", where, enabled = false)
    val note = ui.note ?: c?.says?.takeIf { machine != null && ui.begun == null }?.let(::sentence)
    if (note != null) Text(note, Modifier.padding(start = Spacing.l, top = Spacing.xs), style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
    // Which of their profiles it gets is theirs to know, where there is more than one.
    val profile = ui.begun?.profile ?: c?.profile
    if (ui.profiles.size > 1 && profile != null) {
        Gap(12)
        val label = ui.profiles.firstOrNull { it.id == profile }?.label ?: profile
        if (ui.begun != null) Field("Claude profile", label, enabled = false)
        else Picker("Claude profile", label, ui.profiles.map { PickerOption(it.label, it.id) }, vm::pickProfile)
    }
}

/** What is missing and what they say yes to. */
@Composable
private fun ColumnScope.Says(ui: SetUpUi, last: Modifier) {
    val c = ui.checked
    Gap(16)
    ui.failed?.let {
        Heed(if (it.unsure) "Nobody knows whether it started: ${it.why}." else "It didn't start: ${it.why}.", if (it.unsure) "Look at your sessions before you try again." else null, Modifier.semantics { liveRegion = LiveRegionMode.Polite })
        Gap(12)
    }
    ui.trouble?.let {
        Heed(it, null)
        Gap(12)
    }
    if (c == null) return
    val stop = c.stop
    // The plugin has its sentence below.
    for (m in if (stop != null) listOf(stop) else c.missing.filter { it.what != "plugin" }) {
        Heed(m.says, m.todo)
        Gap(12)
    }
    if (stop != null) return
    // The last line stays clear of the button.
    Column(last.padding(bottom = Spacing.m)) {
        Lead("First it only reads,", " for a few minutes. Then you get one page to approve. Before that it changes nothing and starts nothing.")
        Gap(12)
        Lead("It uses your Claude plan:", " its sessions count as yours. You can pause it or turn it off at any time. It adds no files to the repository.")
        c.has("plugin")?.let {
            Gap(12)
            Text(it.says, style = MaterialTheme.typography.bodyLarge)
        }
        c.before?.let { open ->
            val n = if (open == 0L) "nothing open" else if (open == 1L) "1 open thing" else "$open open things"
            Gap(12)
            Text("${short(ui.project)} had an assistant before, with $n on its list. Starting with an empty list deletes that list.", style = MaterialTheme.typography.bodyLarge, fontWeight = FontWeight.Medium)
        }
    }
}

@Composable
private fun Lead(lead: String, text: String) = Text(
    buildAnnotatedString {
        withStyle(SpanStyle(fontWeight = FontWeight.SemiBold)) { append(lead) }
        append(text)
    },
    style = MaterialTheme.typography.bodyLarge,
)

/** What they pressed is on its way. */
@Composable
private fun Going(b: Begun) {
    val now = rememberNow(counting = true)
    Row(Modifier.padding(top = Spacing.xl), verticalAlignment = Alignment.CenterVertically) {
        CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
        Spacer(Modifier.width(Spacing.m))
        Column(Modifier.semantics { liveRegion = LiveRegionMode.Polite }) { Text("Starting${if (b.machine.isEmpty()) "" else " on ${b.machine}"}", style = MaterialTheme.typography.bodyLarge, fontWeight = FontWeight.Medium) }
        Text(" · ${humanDuration(now - b.since)}", style = MaterialTheme.typography.bodyLarge, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
    val text = when {
        b.gets -> "It gets ${b.project} from GitHub first, which can take a few minutes. You can leave: it goes on."
        now - b.since > LONG_MS -> "This takes longer than usual. You can leave: it goes on."
        else -> "You can leave: it goes on."
    }
    Text(text, Modifier.padding(top = Spacing.s), style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
}

@Composable
private fun Buttons(ui: SetUpUi, vm: SetUpViewModel, reading: Reading, read: Boolean) {
    val haptics = rememberHaptics()
    val scope = rememberCoroutineScope()
    val overlap = with(LocalDensity.current) { 48.dp.roundToPx() }
    val c = ui.checked
    val settled = settled(c, read)
    Answers {
        when {
            ui.project == null -> Main("Start reading", enabled = false) {}
            ui.trouble != null && c == null -> Main("Look again", onClick = vm::lookAgain)
            c == null -> Main("Start reading", enabled = false) {}
            c.stop != null -> Main("Look again", onClick = vm::lookAgain)
            !read -> Main("Show the rest") {
                haptics.tap()
                scope.launch { reading.on(overlap) }
            }
            else -> Begin(ui, c, settled) { keep -> if (vm.begin(c, keep)) haptics.confirm() }
        }
        if (c != null && c.stop == null && c.has("github") != null) TextButton(onClick = vm::lookAgain, Modifier.fillMaxWidth()) { Text("Look again") }
    }
}

/** Each says what it does; to trust the folder before anything else. */
@Composable
private fun Begin(ui: SetUpUi, c: Checked, settled: Boolean, onBegin: (keep: Boolean?) -> Unit) {
    fun says(what: String) = sentence(if (c.has("trust") != null) "trust the folder and $what" else if (c.has("github") != null) "$what without GitHub" else what)
    if (c.before == null) Main(says(if (ui.failed != null) "try again" else "start reading"), enabled = settled) { onBegin(null) }
    else {
        Main(says("go on with that list"), enabled = settled) { onBegin(true) }
        Gap(8)
        OutlinedButton({ onBegin(false) }, Modifier.fillMaxWidth().heightIn(min = 48.dp), enabled = settled, colors = ButtonDefaults.outlinedButtonColors(contentColor = MaterialTheme.colorScheme.error)) { Text(says("start with an empty list")) }
    }
}

@Composable
private fun Main(text: String, enabled: Boolean = true, onClick: () -> Unit) =
    Button(onClick, Modifier.fillMaxWidth().heightIn(min = 52.dp).testTag(START_READING), enabled = enabled) { Text(text) }

/** As the pickers of a new session, for what opens something else or can't be changed. */
@Composable
private fun Field(label: String, value: String, enabled: Boolean, modifier: Modifier = Modifier, onClick: () -> Unit = {}) = androidx.compose.foundation.layout.Box(modifier.fillMaxWidth()) {
    OutlinedTextField(value, {}, Modifier.fillMaxWidth(), readOnly = true, label = { Text(label) }, trailingIcon = if (enabled) ({ Icon(Icons.Default.ArrowDropDown, null) }) else null)
    androidx.compose.foundation.layout.Box(Modifier.matchParentSize().clickable(enabled = enabled, role = Role.Button, onClickLabel = "Choose", onClick = onClick))
}

/** Those they worked in, the latest first; another is typed or pasted. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun Repositories(all: List<RepoRow>, onPick: (String) -> Unit, onDismiss: () -> Unit) {
    var find by rememberSaveable { mutableStateOf("") }
    val now = rememberNow(false)
    val typed = typedProject(find)
    val shown = all.filter { (typed ?: find.trim().lowercase()) in it.project }
    val other = typed?.takeIf { t -> shown.none { it.project == t } }
    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
        Column(Modifier.navigationBarsPadding().imePadding()) {
            Text("An assistant for which repository?", Modifier.padding(horizontal = Spacing.xl), style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold)
            OutlinedTextField(
                find, { find = it }, Modifier.fillMaxWidth().padding(horizontal = Spacing.xl, vertical = Spacing.m).testTag(REPOSITORY_FIND),
                label = { Text("Find one, or paste its GitHub link") }, singleLine = true,
                keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.None, autoCorrectEnabled = false, imeAction = ImeAction.Done),
                keyboardActions = KeyboardActions(onDone = { (typed ?: shown.singleOrNull()?.project)?.let(onPick) }),
            )
            LazyColumn(Modifier.weight(1f, fill = false)) {
                if (other != null) item { Repository(other, "from GitHub", dim = false) { onPick(other) } }
                items(shown, key = { it.project }) { r -> Repository(r.project, if (r.has != null) "has one" else r.at?.let { "${age(now, it)} ago" }.orEmpty(), dim = r.has != null) { onPick(r.project) } }
                if (other == null && shown.isEmpty()) item {
                    Text(if (find.isBlank()) "You have worked in none yet." else "None of yours. Type owner/name, as on GitHub.", Modifier.padding(horizontal = Spacing.xl, vertical = Spacing.l), style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
            }
        }
    }
}

@Composable
private fun Repository(project: String, note: String, dim: Boolean, onClick: () -> Unit) {
    val quiet = MaterialTheme.colorScheme.onSurfaceVariant
    Row(Modifier.fillMaxWidth().clickable(role = Role.Button, onClick = onClick).heightIn(min = 52.dp).padding(horizontal = Spacing.xl, vertical = Spacing.s), verticalAlignment = Alignment.CenterVertically) {
        Text(project, Modifier.weight(1f), style = MaterialTheme.typography.bodyLarge, color = if (dim) quiet else MaterialTheme.colorScheme.onSurface)
        Text(note, Modifier.padding(start = Spacing.m), style = MaterialTheme.typography.labelMedium, color = quiet)
    }
    HorizontalDivider(Modifier.padding(start = Spacing.xl), color = MaterialTheme.colorScheme.outlineVariant)
}

internal fun short(project: String?): String = project.orEmpty().substringAfterLast('/')

private const val LONG_MS = 10_000L
private const val WHAT = "You say what you want. It starts Claude Code sessions that do the work, sees each one through until it is merged and released, and brings you what only you can decide."
