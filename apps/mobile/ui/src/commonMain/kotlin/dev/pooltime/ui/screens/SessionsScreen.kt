package dev.pooltime.ui.screens

import dev.pooltime.ui.screens.board.rememberNow
import dev.pooltime.core.vm.AssistantViewModel
import dev.pooltime.core.lists.underWay
import dev.pooltime.core.lists.questions
import dev.pooltime.core.lists.ListAnswers
import dev.pooltime.core.lists.Assistant
import dev.pooltime.core.lists.SetUpState
import dev.pooltime.ui.screens.setup.BegunRow
import dev.pooltime.ui.screens.setup.OfferRow
import dev.pooltime.ui.screens.setup.SettingUpRow
import dev.pooltime.core.board.secondsLeft
import dev.pooltime.core.board.quoted
import dev.pooltime.core.machines.needLook
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.foundation.clickable
import androidx.compose.material.icons.filled.Info
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Warning
import dev.pooltime.core.outbox.KeptNote
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.combinedClickable
import dev.pooltime.ui.components.focusOnShow
import dev.pooltime.ui.components.BackPress
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.layout.heightIn
import androidx.compose.ui.composed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import dev.pooltime.core.util.debugLog
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.sp
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.pooltime.core.board.boardAsks
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.repo.Link
import dev.pooltime.core.sessions.inside
import dev.pooltime.core.sessions.Group
import dev.pooltime.core.sessions.ViewMode
import dev.pooltime.core.sessions.FlagLine
import dev.pooltime.core.sessions.age
import dev.pooltime.core.sessions.fit
import dev.pooltime.core.sessions.flagLine
import dev.pooltime.core.sessions.groupOf
import dev.pooltime.core.sessions.prsOf
import dev.pooltime.core.sessions.rowAge
import dev.pooltime.core.sessions.startDir
import dev.pooltime.core.sessions.stateLabel
import dev.pooltime.core.sessions.asListed
import dev.pooltime.core.sessions.newsLine
import dev.pooltime.core.sessions.plainLine
import dev.pooltime.core.sessions.summary
import dev.pooltime.ui.components.LocalNewsReader
import dev.pooltime.ui.components.NewsText
import androidx.compose.runtime.DisposableEffect
import androidx.compose.ui.layout.boundsInWindow
import androidx.compose.ui.layout.onGloballyPositioned
import dev.pooltime.core.sessions.summaryIn
import dev.pooltime.core.sessions.summarySpoken
import dev.pooltime.core.sessions.moveNote
import dev.pooltime.core.sessions.OfflineMark
import dev.pooltime.core.sessions.offlineNote
import dev.pooltime.ui.components.OfflineGlyph
import dev.pooltime.core.sessions.tilde
import dev.pooltime.core.util.nowMs
import dev.pooltime.core.vm.SessionsUi
import dev.pooltime.core.sessions.ProfileFilter
import dev.pooltime.core.sessions.profileLabelOf
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.material.icons.filled.ArrowDropDown
import androidx.compose.material3.AssistChip
import androidx.compose.material3.AssistChipDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ListItem
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.RadioButton
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import dev.pooltime.core.vm.SessionsViewModel
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.ui.platform.LocalDensity
import dev.pooltime.ui.components.BarTitle
import dev.pooltime.ui.components.barHeight
import dev.pooltime.ui.components.bottomContentPadding
import dev.pooltime.ui.components.scaffoldTopAndSides
import dev.pooltime.ui.theme.Spacing
import dev.pooltime.ui.components.CenteredMessage
import dev.pooltime.ui.components.DismissedFlag
import dev.pooltime.ui.components.FLAG_TEXT
import dev.pooltime.ui.components.WITH_TEXT
import dev.pooltime.ui.components.LinkBanner
import dev.pooltime.ui.components.AppUpdateBar
import dev.pooltime.ui.components.UpdateBar
import dev.pooltime.ui.components.rememberAppUpdate
import dev.pooltime.ui.platform.rememberAppInstaller
import dev.pooltime.ui.components.SessionColorBarWidth
import dev.pooltime.ui.components.sessionColor
import dev.pooltime.ui.components.sessionColorBar
import dev.pooltime.ui.components.Pill
import dev.pooltime.ui.components.StateGlyph
import dev.pooltime.ui.components.prColor
import dev.pooltime.ui.components.rememberHaptics
import dev.pooltime.ui.components.stateColor
import dev.pooltime.ui.theme.LocalStatusColors
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.koin.compose.viewmodel.koinViewModel

@Composable
fun SessionsScreen(
    selectedId: String? = null,
    onOpen: (FleetSession) -> Unit,
    /** Answer what the assistants ask, one after the other. */
    onAnswer: () -> Unit = {},
    /** Set an assistant up for a project, or for one to be chosen. */
    onSetUp: (project: String, profile: String) -> Unit = { _, _ -> },
    onNew: () -> Unit,
    onSettings: () -> Unit,
    vm: SessionsViewModel = koinViewModel(),
) {
    val ui by vm.ui.collectAsStateWithLifecycle()
    val kept by vm.kept.collectAsStateWithLifecycle()
    val snackbar = remember { SnackbarHostState() }
    val haptics = rememberHaptics()
    // The words outlive this screen (a session opened from the list, the phone turned), and so does their field.
    var searching by rememberSaveable { mutableStateOf(ui.query.isNotEmpty()) }
    // Opened by a tap it takes the keyboard; come back to, it waits for one.
    var tapped by remember { mutableStateOf(false) }
    var profileSheet by remember { mutableStateOf(false) }
    var machinesSheet by remember { mutableStateOf(false) }
    // Ages tick without a new snapshot.
    var now by remember { mutableStateOf(nowMs()) }
    LaunchedEffect(Unit) {
        while (true) {
            delay(15_000)
            now = nowMs()
        }
    }
    LaunchedEffect(vm) { vm.messages.collect { snackbar.showSnackbar(it) } }
    val dismissed by vm.dismissed.collectAsStateWithLifecycle()
    DismissedFlag(dismissed, vm.refusedDismissals, snackbar, onUndo = vm::undoDismiss, onLeave = vm::sendDismissed)
    val scope = androidx.compose.runtime.rememberCoroutineScope()
    // A tap on the chip or a swipe on the header switches at once; a haptic and a short snackbar say to what.
    val switched: (ProfileFilter) -> Unit = { f ->
        haptics.tap()
        // Not in place of an Undo, which has its few seconds only: the chip says it too.
        if (dismissed == null) scope.launch {
            snackbar.currentSnackbarData?.dismiss()
            snackbar.showSnackbar("Showing ${filterName(f, ui)}")
        }
    }
    val swipe = Modifier.profileSwipe(ui.showSwitcher) { step -> switched(vm.cycleProfile(step)) }
    // Back closes the search before it leaves the list (D49).
    BackPress(enabled = searching) {
        searching = false
        vm.setQuery("")
    }
    Scaffold(
        topBar = {
            Column(swipe) {
                TopAppBar(
                    title = {
                        // The profile chip sits beside the title; the title gives way (ellipsis) first.
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Box(Modifier.weight(1f, fill = false)) { SessionsTitle(ui) { haptics.tap(); machinesSheet = true } }
                            if (ui.showSwitcher) {
                                Spacer(Modifier.width(Spacing.s))
                                ProfileChip(
                                    filterLabel(ui),
                                    onClick = { switched(vm.quickSwitch()) },
                                    onLongClick = {
                                        haptics.confirm()
                                        profileSheet = true
                                    },
                                )
                            }
                        }
                    },
                    actions = {
                        IconButton(onClick = {
                            searching = !searching
                            tapped = searching
                            if (!searching) vm.setQuery("")
                        }) { Icon(Icons.Default.Search, "Search") }
                        IconButton(onClick = onSettings) { Icon(Icons.Default.Settings, "Settings") }
                    },
                    // What needs a look wraps under the count instead of being cut off.
                    expandedHeight = barHeight(lines = needLook(ui.machines)?.takeIf { ui.link == Link.Live }?.let { 1 + lookLines(it) } ?: 2),
                    colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
                )
                LinkBanner(ui.link, vm::reconnect)
                HeldAnswer(vm, ui.assistants)
                kept.values.filter { it.stuck }.takeIf { it.isNotEmpty() }?.let { notes ->
                    KeptBar(notes) { haptics.tap(); onOpen(dev.pooltime.core.proto.FleetSession(sessionId = it.session, name = it.name)) }
                }
                ui.updateProblem?.let { UpdateBar(it, onDismiss = { vm.dismissUpdate(it) }) }
                val update = rememberAppUpdate(rememberAppInstaller())
                if (update != null && (ui.link == Link.Live || update.ui.wanted)) AppUpdateBar(update)
            }
        },
        floatingActionButton = {
            ExtendedFloatingActionButton(
                onClick = {
                    haptics.tap()
                    onNew()
                },
                icon = { Icon(Icons.Default.Add, null) },
                text = { Text("New session") },
            )
        },
        snackbarHost = { SnackbarHost(snackbar) },
    ) { pad ->
        if (machinesSheet) MachinesSheet(
            ui.machines, ui.allSessions, now,
            onOpen = { id, name ->
                haptics.tap()
                machinesSheet = false
                onOpen(dev.pooltime.core.proto.FleetSession(sessionId = id, name = name))
            },
        ) { machinesSheet = false }
        if (profileSheet && ui.showSwitcher) {
            ProfileSheet(ui, onPick = {
                haptics.tap()
                vm.setFilter(it)
                profileSheet = false
            }, onDismiss = { profileSheet = false })
        }
        // The list scrolls under the navigation bar; its last row stays clear of it and of the FAB.
        Column(Modifier.scaffoldTopAndSides(pad).fillMaxSize()) {
            if (searching) {
                OutlinedTextField(
                    value = ui.query,
                    onValueChange = vm::setQuery,
                    placeholder = { Text("Search  ·  s:needs  n:name") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth().padding(horizontal = Spacing.edge, vertical = Spacing.xs).then(if (tapped) Modifier.focusOnShow() else Modifier),
                )
            }
            // The counts wrap onto a second line rather than squeezing; the grouping toggle lives
            // here (not in the top bar) so the title keeps its room at large font scales.
            // A horizontal swipe here (as on the title) cycles the profile; the list's rows keep theirs.
            Row(swipe.testTag(SESSIONS_COUNTS).padding(start = Spacing.edge, end = Spacing.xs), verticalAlignment = Alignment.CenterVertically) {
                Counts(ui, Modifier.weight(1f).padding(vertical = Spacing.xs))
                TextButton(onClick = {
                    haptics.tap()
                    vm.setMode(if (ui.mode == ViewMode.State) ViewMode.Folder else ViewMode.State)
                }) { Text(if (ui.mode == ViewMode.State) "By folder" else "By state", maxLines = 1) }
            }
            PullToRefreshBox(isRefreshing = ui.refreshing, onRefresh = vm::refresh, modifier = Modifier.fillMaxSize()) {
                when {
                    !ui.loaded && ui.link is Link.Failed ->
                        CenteredMessage("Can't reach the fleet", (ui.link as Link.Failed).error.message, "Try again", vm::reconnect)
                    !ui.loaded && ui.link is Link.Reconnecting ->
                        CenteredMessage(
                            "Can't reach the fleet",
                            (ui.link as Link.Reconnecting).error?.message ?: "Retrying…",
                            "Try now",
                            vm::reconnect,
                        )
                    !ui.loaded -> CenteredMessage("Connecting…", loading = true)
                    ui.sections.isEmpty() && !ui.hasAssistants && ui.query.isNotEmpty() -> CenteredMessage("No matches", "Nothing matches “${ui.query}”.")
                    ui.sections.isEmpty() && !ui.hasAssistants ->
                        CenteredMessage(
                            "No sessions yet",
                            noneYet(ui),
                        )
                    else -> SessionList(ui, kept, now, selectedId, onOpen, onAnswer, onSetUp, vm, bottomContentPadding(pad, Spacing.fabClearance))
                }
            }
        }
    }
}

/** A row's line about messages sent to it that this device still keeps. */
@Composable
private fun KeptLine(n: KeptNote) {
    val many = n.count > 1
    val (icon, color, text) = when (n.kind) {
        KeptNote.Kind.NotDelivered -> Triple(Icons.Default.Warning, MaterialTheme.colorScheme.error, if (many) "${n.count} messages weren't delivered" else "Your message wasn't delivered")
        KeptNote.Kind.Unsure -> Triple(Icons.Default.Info, LocalStatusColors.current.needsInput, if (many) "Check ${n.count} messages: they may not have arrived" else "Check your message: it may not have arrived")
        // Some go only while their conversation is open.
        KeptNote.Kind.Answer -> Triple(Icons.Default.Refresh, MaterialTheme.colorScheme.onSurfaceVariant, "Your answer is waiting: open to send it")
        KeptNote.Kind.Waiting -> Triple(Icons.Default.Refresh, MaterialTheme.colorScheme.onSurfaceVariant, if (many) "${n.count} messages are waiting to send" else "Your message is waiting to send")
    }
    Row(verticalAlignment = Alignment.CenterVertically) {
        Icon(icon, null, Modifier.size(with(LocalDensity.current) { 12.sp.toDp() }), tint = color)
        Spacer(Modifier.width(6.dp))
        Text(text, style = MaterialTheme.typography.bodyMedium, color = color, maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
}

/**
 * Messages that need their owner, over the list: also the only way to one whose session was removed.
 * It goes when they are dealt with. Opens the first one's session.
 */
@Composable
private fun KeptBar(notes: List<KeptNote>, onOpen: (KeptNote) -> Unit) {
    val color = LocalStatusColors.current.needsInput
    val first = notes.firstOrNull { it.kind == KeptNote.Kind.NotDelivered } ?: notes.first()
    val name = first.name.ifEmpty { "a session" }
    // Named first: the one it opens.
    val text = when {
        notes.size > 1 -> "Messages to $name and ${if (notes.size == 2) "1 other session" else "${notes.size - 1} other sessions"} " +
            if (notes.all { it.kind == KeptNote.Kind.NotDelivered }) "weren't delivered" else "may not have arrived"
        first.kind == KeptNote.Kind.NotDelivered -> "Your message to $name wasn't delivered"
        else -> "Your message to $name may not have arrived"
    }
    dev.pooltime.ui.components.ActionBar(color, Modifier.testTag(KEPT_BAR), action = "Open", onAction = { onOpen(first) }) {
        Text(text, style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.Medium)
    }
}

const val KEPT_BAR = "kept-bar"

/** Test tags: the profile chip in the title, a row's profile tag, a profile in the sheet, the counts row, an offline row. */
const val PROFILE_CHIP = "profile-chip"

/** The title, while a tap on it shows the machines. */
const val MACHINES_LINK = "machines-link"
const val OFFLINE_ROW = "offline-row"
const val SESSIONS_COUNTS = "sessions-counts"
const val PROFILE_TAG = "profile-tag"
fun profileOptionTag(id: String?) = "profile-option:${id ?: "all"}"

/** The chip's word: short, so the title keeps its room. */
private fun filterLabel(ui: SessionsUi): String = when (val f = ui.filter) {
    ProfileFilter.All -> "All"
    is ProfileFilter.Only -> ui.profiles.firstOrNull { it.id == f.id }?.label ?: f.id
}

/** The snackbar's name for [f]. */
private fun filterName(f: ProfileFilter, ui: SessionsUi): String = when (f) {
    ProfileFilter.All -> "all profiles"
    is ProfileFilter.Only -> ui.profiles.firstOrNull { it.id == f.id }?.label ?: f.id
}

/** How far a finger must travel sideways on the header before it switches the profile. */
private val ProfileSwipeThreshold = 48.dp

/**
 * A horizontal swipe on the header cycles the profile: left the next, right the one before. Only a
 * drag past the touch slop sideways is taken, so taps on the bar's buttons still land; nothing on
 * the header scrolls vertically.
 */
private fun Modifier.profileSwipe(enabled: Boolean, onSwipe: (step: Int) -> Unit): Modifier = composed {
    if (!enabled) return@composed this
    val swiped by androidx.compose.runtime.rememberUpdatedState(onSwipe)
    pointerInput(Unit) {
        val threshold = ProfileSwipeThreshold.toPx()
        var travel = 0f
        detectHorizontalDragGestures(
            onDragStart = { travel = 0f },
            onDragEnd = { if (kotlin.math.abs(travel) >= threshold) swiped(if (travel < 0) 1 else -1) },
            onHorizontalDrag = { change, dx ->
                change.consume()
                travel += dx
            },
        )
    }
}

private fun countsLine(needYou: Int, working: Int) = "$needYou need you · $working working"

/**
 * Looks like an assist chip; a tap flips to the previous profile, a long press opens the sheet. Both
 * are offered to accessibility services with their own labels.
 */
@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun ProfileChip(label: String, onClick: () -> Unit, onLongClick: () -> Unit) {
    androidx.compose.material3.Surface(
        shape = AssistChipDefaults.shape,
        color = androidx.compose.ui.graphics.Color.Transparent,
        border = androidx.compose.foundation.BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
    ) {
        Row(
            Modifier
                .testTag(PROFILE_CHIP)
                .combinedClickable(
                    onClickLabel = "Switch profile",
                    onLongClickLabel = "Choose profile",
                    onClick = onClick,
                    onLongClick = onLongClick,
                )
                .heightIn(min = AssistChipDefaults.Height)
                .padding(start = Spacing.m, end = Spacing.s),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(label, style = MaterialTheme.typography.labelLarge, maxLines = 1, overflow = TextOverflow.Ellipsis)
            Icon(Icons.Default.ArrowDropDown, null, Modifier.padding(start = Spacing.xs).size(AssistChipDefaults.IconSize))
        }
    }
}

/** All, then each profile with what its list would show; the current one is checked. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun ProfileSheet(ui: SessionsUi, onPick: (ProfileFilter) -> Unit, onDismiss: () -> Unit) {
    ModalBottomSheet(onDismissRequest = onDismiss) {
        Column(Modifier.selectableGroup().navigationBarsPadding().padding(bottom = Spacing.l)) {
            Text(
                "Claude profile",
                style = MaterialTheme.typography.titleMedium,
                modifier = Modifier.padding(horizontal = Spacing.edge, vertical = Spacing.s),
            )
            // Every profile's sessions, each counted once (the badge's number).
            ProfileSheetRow(
                "All profiles",
                countsLine(ui.allCounts.blocked, ui.allCounts.working),
                ui.filter == ProfileFilter.All,
                profileOptionTag(null),
            ) { onPick(ProfileFilter.All) }
            for (p in ui.profiles) ProfileSheetRow(p.label, countsLine(p.needYou, p.working), ui.filter == ProfileFilter.Only(p.id), profileOptionTag(p.id)) {
                onPick(ProfileFilter.Only(p.id))
            }
        }
    }
}

@Composable
private fun ProfileSheetRow(label: String, counts: String?, selected: Boolean, tag: String, onClick: () -> Unit) {
    ListItem(
        headlineContent = { Text(label, fontWeight = if (selected) FontWeight.SemiBold else null) },
        supportingContent = counts?.let { { Text(it) } },
        leadingContent = { RadioButton(selected = selected, onClick = null) },
        colors = ListItemDefaults.colors(containerColor = androidx.compose.ui.graphics.Color.Transparent),
        modifier = Modifier.testTag(tag).selectable(selected = selected, role = Role.RadioButton, onClick = onClick),
    )
}

/** The lines [look] may need under the title, beside the profile chip: more when two things are said. */
@Composable
private fun lookLines(look: String): Int = (if (LocalDensity.current.fontScale > 1.3f) 3 else 2) + if (" · " in look) 1 else 0

/** The title over the connection's state; a tap opens the machines while it says how many there are. */
@Composable
private fun SessionsTitle(ui: SessionsUi, onMachines: () -> Unit) {
    val text = linkText(ui)
    if (ui.link != Link.Live) return BarTitle("Sessions", text)
    val look = needLook(ui.machines)
    val warn = LocalStatusColors.current.needsInput
    val sub = buildAnnotatedString {
        append(text)
        if (look != null) {
            append(" · ")
            withStyle(SpanStyle(color = warn)) { append(look) }
        }
    }
    Box(Modifier.testTag(MACHINES_LINK).clickable(onClickLabel = "Show the machines", role = Role.Button, onClick = onMachines)) {
        BarTitle("Sessions", sub, subtitleLines = look?.let { lookLines(it) } ?: 1, underlined = text.indexOf("· ") + 2 until text.length)
    }
}

private fun linkText(ui: SessionsUi): String = when (ui.link) {
    Link.Live -> "Live · ${ui.machinesOnline}/${ui.machinesTotal} machines"
    Link.Connecting, Link.Idle -> if (ui.cached) "Connecting… · last known" else "Connecting…"
    is Link.Reconnecting -> "Reconnecting…"
    is Link.Failed -> "Disconnected"
}

@Composable
private fun Counts(ui: SessionsUi, modifier: Modifier) {
    val c = LocalStatusColors.current
    FlowRow(modifier, horizontalArrangement = Arrangement.spacedBy(Spacing.s), verticalArrangement = Arrangement.spacedBy(Spacing.xs)) {
        if (ui.counts.blocked > 0) Pill("${ui.counts.blocked} need input", c.needsInput)
        if (ui.counts.news > 0) Pill("${ui.counts.news} news", MaterialTheme.colorScheme.onSurface)
        if (ui.counts.working > 0) Pill("${ui.counts.working} working", c.working)
        if (ui.counts.idle > 0) Pill("${ui.counts.idle} idle", c.muted)
        if (ui.counts.completed > 0) Pill("${ui.counts.completed} done", c.muted)
        if (ui.counts.scheduled > 0) Pill("↻ ${ui.counts.scheduled} scheduled", c.done)
        if (ui.counts.automated > 0) Pill("${ui.counts.automated} automated", c.muted)
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun SessionList(ui: SessionsUi, kept: Map<String, KeptNote>, now: Long, selectedId: String?, onOpen: (FleetSession) -> Unit, onAnswer: () -> Unit, onSetUp: (String, String) -> Unit, vm: SessionsViewModel, contentPadding: PaddingValues) {
    // Push-to-screen latency: logged when the list composes a new snapshot.
    val shown = ui.updatedAt
    SideEffect { shown?.let { debugLog("composed snapshot of $it at ${nowMs()} (+${nowMs() - it} ms)") } }
    // Rows never move under the finger (D50): a touch or a scroll freezes the order until shortly after.
    val list = rememberLazyListState()
    // Where the button over the list's end begins: news under it is not all on screen.
    val floats = with(LocalDensity.current) { contentPadding.calculateBottomPadding().toPx() }
    var listEnd by remember { mutableStateOf(0f) }
    val clear = remember(floats) { { listEnd - floats } }
    // News on a row listed here needs no banner over it.
    val reader = LocalNewsReader.current
    val listed = remember(ui.sections, ui.assistants, ui.settingUp, ui.collapsed) {
        ui.sections.filter { it.key !in ui.collapsed }.flatMapTo(HashSet()) { sec -> sec.sessions.map { it.sessionId } }.apply { if (ASSISTANTS_KEY !in ui.collapsed) {
            ui.assistants.mapTo(this) { it.id }
            ui.settingUp.mapTo(this) { it.id }
        } }
    }
    DisposableEffect(reader, listed) {
        reader?.listed = listed
        onDispose { reader?.listed = emptySet() }
    }
    // The assistants are read after the sessions: their group comes in at the top, not out of sight over it.
    val had = remember { BooleanArray(1) }
    if (ui.hasAssistants != had[0]) {
        had[0] = ui.hasAssistants
        if (had[0] && !list.canScrollBackward) list.requestScrollToItem(0)
    }
    var touching by remember { mutableStateOf(false) }
    val interacting = touching || list.isScrollInProgress
    LaunchedEffect(interacting) { vm.onListInteraction(interacting) }
    LazyColumn(
        state = list,
        modifier = Modifier.fillMaxSize().onGloballyPositioned { listEnd = it.boundsInWindow().bottom }.pointerInput(Unit) {
            awaitEachGesture {
                // Observe only (Initial pass, nothing consumed), so taps and scrolls work as usual.
                awaitFirstDown(requireUnconsumed = false, pass = PointerEventPass.Initial)
                touching = true
                do {
                    val e = awaitPointerEvent(PointerEventPass.Initial)
                } while (e.changes.any { it.pressed })
                touching = false
            }
        },
        contentPadding = contentPadding,
    ) {
        if (ui.hasAssistants) {
            val folded = ASSISTANTS_KEY in ui.collapsed
            item(key = ASSISTANTS_KEY) { AssistantsHeader(folded) { vm.toggle(ASSISTANTS_KEY) } }
            if (!folded) {
                val waiting = if (ui.query.isEmpty()) ui.assistants.sumOf { it.asks.size + it.opening } else 0
                if (waiting > 0) item(key = "answer") { AnswerButton(waiting, onAnswer) }
                items(ui.assistants, key = { "a:${it.list.id}" }) { a -> AssistantRow(a, ui.offline[a.id], now, a.id == selectedId, kept[a.id], clear) { onOpen(a.session ?: FleetSession(sessionId = a.id, name = a.list.title)) } }
                items(ui.settingUp, key = { "u:${it.list.id}" }) { u -> SettingUpRow(u, u.id.isNotEmpty() && u.id == selectedId) { if (u.id.isEmpty() || u.setUp.state == SetUpState.Failed) onSetUp(u.list.project, u.list.profile) else onOpen(u.session ?: FleetSession(sessionId = u.id, name = u.list.title)) } }
                items(ui.begun, key = { "b:${it.project}" }) { b -> BegunRow(b) { onSetUp(b.project, b.profile) } }
                ui.offer?.let { o -> item(key = "offer") { OfferRow(o, { onSetUp(o.project.orEmpty(), "") }, vm::hideOffer) } }
            }
        }
        if (ui.sections.isEmpty() && ui.query.isEmpty()) item(key = "none") {
            Text("No sessions yet. ${noneYet(ui)}", Modifier.padding(horizontal = Spacing.edge, vertical = Spacing.l), style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        for (sec in ui.sections) {
            val folded = sec.key in ui.collapsed
            item(key = "h:${sec.key}") {
                Row(
                    Modifier.animateItem().fillMaxWidth().combinedClickable(onClick = { vm.toggle(sec.key) }).padding(start = 12.dp, end = 16.dp, top = 14.dp, bottom = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Icon(
                        if (folded) Icons.AutoMirroredKeyboardArrowRight else Icons.Default.KeyboardArrowDown,
                        null,
                        Modifier.size(18.dp),
                        tint = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    Spacer(Modifier.width(4.dp))
                    Text(sec.title, style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = if (sec.group == Group.Automated) Modifier else Modifier.weight(1f))
                    if (sec.group == Group.Automated) {
                        // What is inside, since it starts folded.
                        Text(
                            inside(sec.sessions),
                            style = MaterialTheme.typography.labelMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.padding(horizontal = 8.dp).weight(1f),
                        )
                    }
                    Text("${sec.sessions.size}", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
            }
            if (!folded) {
                items(sec.sessions, key = { "s:${sec.key}:${it.sessionId}" }) { s ->
                    // Reorders (when the list thaws) animate, so a row is seen moving rather than swapped.
                    Box(Modifier.animateItem()) {
                        val tag = if (ui.tagRows) profileLabelOf(s, ui.profiles) else null
                        val offline = ui.offline[s.sessionId]
                        // Nothing can be sent to an offline session: no swipe to pin, no menu.
                        if (offline != null) {
                            SessionRow(s, now, ui.mode, s.sessionId == selectedId, tag, onOpen, vm, clear, offline, ui.modelPills[s.sessionId], kept[s.sessionId])
                        } else {
                            SwipeActions(s, onPin = vm::togglePin) {
                                SessionRow(s, now, ui.mode, s.sessionId == selectedId, tag, onOpen, vm, clear, modelTag = ui.modelPills[s.sessionId], kept = kept[s.sessionId])
                            }
                        }
                    }
                }
            }
        }
    }
}

private fun noneYet(ui: SessionsUi) = "${ui.machinesOnline} of ${ui.machinesTotal} machines online. Start one with New session."

/** Test tags of the assistants' group: the button over them, and an assistant's row. */
const val ANSWER_BUTTON = "assistants-answer"
const val HELD_ANSWER = "assistants-held"
fun assistantRowTag(list: String) = "assistant:$list"

private const val ASSISTANTS_KEY = "h:assistants"

@Composable
private fun AssistantsHeader(folded: Boolean, onClick: () -> Unit) =
    Row(Modifier.fillMaxWidth().combinedClickable(onClick = onClick).padding(start = 12.dp, end = 16.dp, top = 14.dp, bottom = 6.dp), verticalAlignment = Alignment.CenterVertically) {
        Icon(if (folded) Icons.AutoMirroredKeyboardArrowRight else Icons.Default.KeyboardArrowDown, null, Modifier.size(18.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
        Spacer(Modifier.width(4.dp))
        Text("Assistants", style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.SemiBold)
    }

/** To what all of them ask, one question after the other. */
@Composable
private fun AnswerButton(n: Int, onClick: () -> Unit) {
    val color = LocalStatusColors.current.needsInput
    androidx.compose.material3.Surface(
        onClick = onClick, shape = MaterialTheme.shapes.large, color = color.copy(alpha = 0.14f), contentColor = color,
        modifier = Modifier.fillMaxWidth().padding(horizontal = Spacing.edge, vertical = Spacing.xs).testTag(ANSWER_BUTTON),
    ) {
        Row(Modifier.heightIn(min = 48.dp).padding(horizontal = Spacing.l, vertical = Spacing.m), verticalAlignment = Alignment.CenterVertically) {
            Text(AssistantViewModel.answer(n), Modifier.weight(1f), style = MaterialTheme.typography.bodyLarge, fontWeight = FontWeight.SemiBold)
            Icon(Icons.Default.KeyboardArrowRight, null, Modifier.size(22.dp))
        }
    }
}

/** An assistant: what it waits for, else what it has under way. */
@Composable
private fun AssistantRow(a: Assistant, offline: OfflineMark?, now: Long, selected: Boolean, kept: KeptNote?, clear: () -> Float, onOpen: () -> Unit) {
    val s = a.session
    val c = MaterialTheme.colorScheme
    val needs = LocalStatusColors.current.needsInput
    val line = with(LocalDensity.current) { MaterialTheme.typography.bodyLarge.lineHeight.toDp() }
    val glyph = Modifier.padding(top = ((line - 12.dp) / 2).coerceAtLeast(0.dp))
    Column(Modifier.testTag(assistantRowTag(a.list.id))) {
        Row(
            Modifier.fillMaxWidth().background(if (selected) LocalStatusColors.current.selected else androidx.compose.ui.graphics.Color.Transparent)
                .then(if (s != null) Modifier.sessionColorBar(sessionColor(s)) else Modifier)
                .combinedClickable(onClick = onOpen).padding(start = SessionColorBarWidth + 10.dp, end = 16.dp, top = 10.dp, bottom = 10.dp),
        ) {
            if (a.open > 0) Box(glyph.size(12.dp).background(needs, androidx.compose.foundation.shape.CircleShape))
            else if (s == null || offline != null) OfflineGlyph(glyph) else StateGlyph(s, glyph)
            Spacer(Modifier.width(12.dp))
            Column(Modifier.weight(1f)) {
                Text(a.list.title, style = MaterialTheme.typography.bodyLarge, fontWeight = FontWeight.SemiBold, maxLines = 2, overflow = TextOverflow.Ellipsis)
                val own = s?.takeIf { a.stuck }?.let { it.needsYou?.what?.let(::plainLine) ?: summary(it) }?.ifBlank { null }
                Text(
                    if (a.open > 0) questions(a.open) else own ?: if (offline != null) "${offlineNote(offline, now)} · ${underWay(a.list)}" else underWay(a.list),
                    style = MaterialTheme.typography.bodyMedium, color = if (a.waits) needs else c.onSurfaceVariant, maxLines = 2, overflow = TextOverflow.Ellipsis,
                )
                // What it last told its owner, until they have seen it.
                s?.let { newsLine(it, ViewMode.State, away = offline != null) }?.takeIf { it.unseen }?.let { NewsText(s, it, clear) }
                kept?.let { KeptLine(it) }
            }
        }
        HorizontalDivider(Modifier.padding(start = 40.dp), color = c.outlineVariant.copy(alpha = 0.5f))
    }
}

/** The answer given last, after which its questions were over: it can still be taken back. */
@Composable
private fun HeldAnswer(vm: SessionsViewModel, all: List<Assistant>) {
    val given by vm.held.collectAsStateWithLifecycle()
    val sent by vm.heldNeed.collectAsStateWithLifecycle()
    val held = given
    val need = sent
    if (held == null && need == null) return
    val now = rememberNow(counting = true)
    dev.pooltime.ui.components.ActionBar(MaterialTheme.colorScheme.primary, Modifier.testTag(HELD_ANSWER), content = MaterialTheme.colorScheme.onSurface, actions = { TextButton(onClick = vm::undoAnswer) { Text("Undo", maxLines = 1) } }) {
        val label = held?.label ?: need!!.label
        val to = if (held == null) need!!.name.ifEmpty { "its session" } else all.firstOrNull { it.list.id == held.list }?.list?.title ?: "the assistant"
        Text("${quoted(label)} goes to $to in ${secondsLeft(held?.goes ?: need!!.goes, now, ListAnswers.HOLD_FOR_GOOD_MS)} s", style = MaterialTheme.typography.bodyMedium)
    }
}

private val Icons.AutoMirroredKeyboardArrowRight get() = Icons.Default.KeyboardArrowRight

/** Test tag of a row's model pill. */
const val MODEL_TAG = "model-tag"

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun SessionRow(
    s: FleetSession,
    now: Long,
    mode: ViewMode,
    selected: Boolean,
    profileTag: String?,
    onOpen: (FleetSession) -> Unit,
    vm: SessionsViewModel,
    /** Where, in the window, the list ends that nothing floats over. */
    clear: () -> Float,
    offline: OfflineMark? = null,
    /** Its model, when off its profile's default. */
    modelTag: String? = null,
    /** Messages sent to it that this device still keeps. */
    kept: KeptNote? = null,
) {
    val folderMode = mode == ViewMode.Folder
    var menu by remember { mutableStateOf(false) }
    val haptics = rememberHaptics()
    Column {
    Box {
        // The title takes the row's full width, up to two lines; everything else (state, machine,
        // folder, PRs, age) goes on the lines under it. The session's colour is a bar down the
        // leading edge, the full height of the row.
        Row(
            Modifier.fillMaxWidth()
                .background(if (selected) LocalStatusColors.current.selected else androidx.compose.ui.graphics.Color.Transparent)
                .sessionColorBar(sessionColor(s))
                .combinedClickable(onClick = { onOpen(s) }, onLongClick = if (offline != null) null else {
                    {
                        haptics.confirm()
                        menu = true
                    }
                })
                .then(if (offline != null) Modifier.testTag(OFFLINE_ROW) else Modifier)
                .padding(start = SessionColorBarWidth + 10.dp, end = 16.dp, top = 10.dp, bottom = 10.dp),
        ) {
            // Centred on the name's first line at any font scale.
            val nameLine = with(LocalDensity.current) { MaterialTheme.typography.bodyLarge.lineHeight.toDp() }
            val glyphPad = Modifier.padding(top = ((nameLine - 12.dp) / 2).coerceAtLeast(0.dp))
            if (offline != null) OfflineGlyph(glyphPad) else StateGlyph(s, glyphPad)
            Spacer(Modifier.width(12.dp))
            Column(Modifier.weight(1f)) {
                Text(
                    s.name.ifEmpty { s.sessionId.take(8) },
                    style = MaterialTheme.typography.bodyLarge,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
                val blocked = s.state == dev.pooltime.core.proto.SessionState.Blocked && s.with == null
                val said = asListed(s, mode)
                val sum = summary(said)
                val line = if (folderMode) "${stateLabel(s)}${if (sum.isNotEmpty()) " · $sum" else ""}" else sum
                // What its flag asks for, in place of what it is doing.
                val flag = flagLine(s, underNeedsInput = !folderMode && groupOf(s) == Group.NeedsInput)
                // A move (running, or lately ended) says where it is in place of the summary.
                val move = s.moving?.let(::moveNote)
                // What it last told its owner: the row's line, or one more under what it asks.
                val news = newsLine(s, mode, away = offline != null)
                if (offline != null) {
                    // Where its machine is, in place of what it was doing (not known while away).
                    Text(
                        offlineNote(offline, now),
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                } else if (move != null) {
                    Text(
                        move.text,
                        style = MaterialTheme.typography.bodyMedium,
                        color = moveColor(move.tone),
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                } else if (flag != null) {
                    FlagText(flag, stateColor(s))
                } else if (news != null && !news.under) {
                    NewsText(s, news, clear)
                } else if (line.isNotEmpty()) {
                    // What a waiting session needs gets two lines, whoever is to answer; anything else one, so rows stay compact.
                    val style = MaterialTheme.typography.bodyMedium
                    val color = if (blocked) stateColor(s) else if (boardAsks(s) > 0) LocalStatusColors.current.needsInput else MaterialTheme.colorScheme.onSurfaceVariant
                    if (s.with != null) {
                        val lead = line.removeSuffix(sum)
                        TwoLines(s to lead, style, color, Modifier.testTag(WITH_TEXT).spoken(summarySpoken(said)?.let { lead + it })) { fits ->
                            lead + summaryIn(said) { fits(lead + it) }
                        }
                    } else {
                        Text(line, style = style, color = color, maxLines = if (blocked) 2 else 1, overflow = TextOverflow.Ellipsis)
                    }
                }
                if (news?.under == true) NewsText(s, news, clear)
                kept?.let { KeptLine(it) }
                Row(Modifier.padding(top = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                    Row(Modifier.weight(1f), horizontalArrangement = Arrangement.spacedBy(6.dp), verticalAlignment = Alignment.CenterVertically) {
                        Text(
                            if (folderMode) s.machine else "${s.machine} · ${tilde(startDir(s))}",
                            style = MaterialTheme.typography.labelMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f, fill = false),
                        )
                        if (profileTag != null) Pill(profileTag, MaterialTheme.colorScheme.onSurfaceVariant, Modifier.testTag(PROFILE_TAG))
                        if (modelTag != null) Pill(modelTag, MaterialTheme.colorScheme.onSurfaceVariant, Modifier.testTag(MODEL_TAG))
                        val prs = prsOf(s)
                        if (prs.size == 1) Pill("#${prs[0].number}", prColor(prs[0]))
                        if (prs.size > 1) Pill("${prs.size} PRs", prColor(prs[0]))
                    }
                    Spacer(Modifier.width(8.dp))
                    if (offline == null) Text(age(now, rowAge(s)), style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1)
                }
            }
        }
        DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
            s.needsYou?.let { flag ->
                DropdownMenuItem(text = { Text("Dismiss \"${shortened(flag.what, 28)}\"") }, onClick = {
                    menu = false
                    vm.dismissFlag(s)
                })
            }
            DropdownMenuItem(text = { Text(if (s.pinned) "Unpin" else "Pin") }, onClick = {
                menu = false
                vm.togglePin(s)
            })
            if (vm.ui.value.canAutomate) {
                DropdownMenuItem(text = { Text(if (s.automated == null) "Mark automated" else "Not automated") }, onClick = {
                    menu = false
                    vm.toggleAutomated(s)
                })
            }
            DropdownMenuItem(text = { Text("Stop") }, onClick = {
                menu = false
                vm.stop(s)
            })
            DropdownMenuItem(text = { Text("Remove", color = MaterialTheme.colorScheme.error) }, onClick = {
                menu = false
                vm.remove(s)
            })
        }
    }
    HorizontalDivider(Modifier.padding(start = 40.dp), color = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f))
    }
}

private fun shortened(text: String, max: Int): String = if (text.length <= max) text else text.take(max - 1).trimEnd() + "…"

/** A flag's words on a row: two lines, as a question gets, of which the end that says it still works is not cut. */
@Composable
private fun FlagText(line: FlagLine, color: androidx.compose.ui.graphics.Color) =
    TwoLines(line, MaterialTheme.typography.bodyMedium, color, Modifier.testTag(FLAG_TEXT).spoken(line.spoken)) { line.fit(it) }

/** [words] are what a screen reader says for a text that shows others; null leaves it that. */
private fun Modifier.spoken(words: String?): Modifier = if (words == null) this else semantics { contentDescription = words }

/** The two lines of a row that [words], made of [of], cuts to the room itself: it is told what fits. */
@Composable
private fun TwoLines(of: Any, style: TextStyle, color: androidx.compose.ui.graphics.Color, modifier: Modifier, words: (fits: (String) -> Boolean) -> String) {
    val measurer = rememberTextMeasurer()
    BoxWithConstraints {
        val room = Constraints(maxWidth = constraints.maxWidth)
        val text = remember(of, room, style, measurer) {
            words { !measurer.measure(it, style, maxLines = 2, constraints = room).hasVisualOverflow }
        }
        Text(text, modifier, style = style, color = color, maxLines = 2, overflow = TextOverflow.Ellipsis)
    }
}

/**
 * Swipe a row right to pin or unpin it (M5c). The row springs back: the pin is applied
 * (optimistically) and confirmed by a snackbar, never by removing the row from under the finger.
 * There is no left swipe: it used to stop the session, which was too easy to do by accident. Stop is
 * in the row's long-press menu and the session's own menu.
 */
@Composable
internal fun SwipeActions(s: FleetSession, onPin: (FleetSession) -> Unit, content: @Composable () -> Unit) {
    val haptics by androidx.compose.runtime.rememberUpdatedState(rememberHaptics())
    val state = androidx.compose.material3.rememberSwipeToDismissBoxState()
    val scope = androidx.compose.runtime.rememberCoroutineScope()
    // SwipeToDismissBox runs onDismiss from a LaunchedEffect keyed on the lambda itself, while the
    // row is still swiped out. A lambda capturing `s` changes when the action's own optimistic
    // update comes back (the row stays in place: the list is frozen under the finger), so the
    // effect restarted and ran the action again: pin, unpin, pin… once a frame, each new reset
    // animation cancelling the last. One lambda for the row's life, reading the latest session.
    val current by androidx.compose.runtime.rememberUpdatedState(s)
    val pin by androidx.compose.runtime.rememberUpdatedState(onPin)
    val onDismiss: (androidx.compose.material3.SwipeToDismissBoxValue) -> Unit = remember(state) {
        { value ->
            if (value == androidx.compose.material3.SwipeToDismissBoxValue.StartToEnd) {
                haptics.confirm()
                pin(current)
            }
            scope.launch { state.reset() }
        }
    }
    androidx.compose.material3.SwipeToDismissBox(
        state = state,
        backgroundContent = {
            if (state.dismissDirection == androidx.compose.material3.SwipeToDismissBoxValue.StartToEnd) {
                val color = MaterialTheme.colorScheme.primary
                Box(Modifier.fillMaxSize().background(color.copy(alpha = 0.16f)).padding(horizontal = 24.dp), contentAlignment = Alignment.CenterStart) {
                    Text(if (s.pinned) "Unpin" else "Pin", color = color, style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.SemiBold)
                }
            }
        },
        enableDismissFromEndToStart = false,
        onDismiss = onDismiss,
    ) { Box(Modifier.background(MaterialTheme.colorScheme.background)) { content() } }
}
