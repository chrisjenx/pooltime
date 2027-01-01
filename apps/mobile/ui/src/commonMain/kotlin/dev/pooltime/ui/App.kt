package dev.pooltime.ui

import dev.pooltime.core.lists.Turns
import dev.pooltime.ui.screens.AssistantScreen
import dev.pooltime.core.sessions.counts
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.material3.SnackbarDuration
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.SnackbarResult
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp
import dev.pooltime.ui.components.rememberHaptics
import dev.pooltime.core.repo.NewsReader
import dev.pooltime.ui.components.Cue
import dev.pooltime.ui.components.CueVisuals
import dev.pooltime.ui.components.LocalNewsReader
import dev.pooltime.ui.components.LocalPromptGuard
import dev.pooltime.ui.components.PromptGuard
import dev.pooltime.ui.components.floats
import dev.pooltime.core.sessions.Group
import dev.pooltime.core.sessions.stateGroup
import androidx.compose.material3.SnackbarVisuals
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.buffer
import kotlinx.coroutines.flow.distinctUntilChanged
import dev.pooltime.ui.components.NewsVisuals
import dev.pooltime.ui.components.readsNews
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch

import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.material3.FilledTonalButton
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import dev.pooltime.ui.theme.Spacing
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.Saver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.LifecycleStartEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.navigation3.runtime.NavEntry
import androidx.navigation3.runtime.entryProvider
import dev.pooltime.core.DeepLinks
import dev.pooltime.core.Incoming
import dev.pooltime.core.NewTarget
import dev.pooltime.core.Shared
import dev.pooltime.core.chat.ChatRepository
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.withShared
import dev.pooltime.core.board.boardOf
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.nav.NavState
import dev.pooltime.core.nav.Route
import dev.pooltime.core.nav.Tab
import dev.pooltime.core.notify.WaitingNotifications
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.repo.SettingsRepository
import dev.pooltime.ui.components.rememberResizableSplit
import dev.pooltime.ui.platform.rememberNotificationPermission
import dev.pooltime.ui.screens.ChatListScreen
import dev.pooltime.ui.screens.ChatScreen
import dev.pooltime.ui.screens.FileViewerScreen
import dev.pooltime.ui.screens.NewSessionScreen
import dev.pooltime.ui.screens.OnboardingScreen
import dev.pooltime.ui.screens.PoolScreen
import dev.pooltime.ui.screens.BrowserScreen
import dev.pooltime.ui.screens.SessionDetailScreen
import dev.pooltime.ui.screens.SessionsScreen
import dev.pooltime.ui.screens.SettingsScreen
import dev.pooltime.ui.screens.setup.SetUpPageScreen
import dev.pooltime.ui.screens.setup.SetUpScreen
import dev.pooltime.ui.theme.PooltimeTheme
import org.koin.compose.koinInject

/** The whole app: the join screen until this device has credentials, then the fleet. */
@Composable
fun PooltimeApp() {
    val settings by koinInject<SettingsRepository>().settings.collectAsStateWithLifecycle()
    val creds by koinInject<ConnectionRepository>().credentials.collectAsStateWithLifecycle()
    PooltimeTheme(settings.theme) {
        androidx.compose.runtime.CompositionLocalProvider(dev.pooltime.ui.platform.LocalVoiceInput provides settings.voice) {
            if (creds == null) OnboardingScreen() else Main()
        }
    }
}

/** The navigation state survives rotation, folding and process death as its JSON. */
private val NavSaver = Saver<MutableState<NavState>, String>(
    save = { it.value.save() },
    restore = { mutableStateOf(NavState.restore(it)) },
)

private const val FALLBACK_MODEL = "claude-sonnet-4-5"

@Composable
private fun Main() {
    // Navigation 3: the back stacks are ours (D43), one per tab, in one saved value.
    var nav by rememberSaveable(saver = NavSaver) { mutableStateOf(NavState()) }
    fun go(r: Route) {
        nav = nav.navigate(r)
    }
    fun back() {
        nav.back()?.let { nav = it }
    }

    // The live stream follows the app: paused in the background, resumed (with a fresh snapshot,
    // which every connect starts with) in the foreground. Drafts are written before the app may be
    // killed in the background.
    val sessions = koinInject<SessionsRepository>()
    val drafts = koinInject<DraftStore>()
    // Answers on boards go, or don't, whatever screen is open. What was just sent when the app is
    // left still goes: the stream stays until then.
    val presence = koinInject<dev.pooltime.core.repo.Presence>()
    val remade = dev.pooltime.ui.platform.rememberBeingRemade()
    LifecycleStartEffect(presence) {
        presence.opened()
        onStopOrDispose {
            presence.left(returning = remade())
            drafts.flush()
        }
    }
    // "Started waiting" notifications follow the same stream; permission is asked once, up front.
    val waiting = koinInject<WaitingNotifications>()
    val settings by koinInject<SettingsRepository>().settings.collectAsStateWithLifecycle()
    val askPermission = rememberNotificationPermission()
    LaunchedEffect(waiting) { waiting.start() }
    // Whether the owner has seen a session's news: while the app is in front, by what they touch.
    val reader = koinInject<NewsReader>()
    LifecycleResumeEffect(reader) {
        reader.front(true)
        onPauseOrDispose { reader.front(false) }
    }
    // In the foreground a session that starts waiting gets no system notification: a tick and a
    // short banner over the screen instead (none for the session on screen).
    val cue = remember { SnackbarHostState() }
    val haptics = rememberHaptics()
    // Over a permission prompt none may stand: they wait until it is gone.
    val guard = remember { PromptGuard() }
    /** Shows [visuals] until its time is up or it is [over]; whether Open was tapped. */
    suspend fun banner(visuals: SnackbarVisuals, over: (dev.pooltime.core.repo.SessionsState) -> Boolean): Boolean = coroutineScope {
        val goes = launch {
            val shown = snapshotFlow { cue.currentSnackbarData }.first { it?.visuals === visuals }
            sessions.state.first(over)
            shown?.dismiss()
        }
        val r = cue.showSnackbar(visuals)
        goes.cancel()
        r == SnackbarResult.ActionPerformed
    }
    LaunchedEffect(waiting) {
        waiting.inApp.collect { alert ->
            haptics.confirm()
            // One that waits for a prompt to go keeps its turn.
            if (!guard.open) cue.currentSnackbarData?.dismiss()
            launch {
                snapshotFlow { guard.open }.first { !it }
                // Answered, or opened, meanwhile: it goes.
                fun over(st: dev.pooltime.core.repo.SessionsState) =
                    waiting.viewing == alert.sessionId || st.snapshot?.sessions?.firstOrNull { it.sessionId == alert.sessionId }?.let { stateGroup(it) != Group.NeedsInput } == true
                if (!over(sessions.state.value) && banner(CueVisuals(alert.cue), ::over)) nav = nav.openSession(alert.sessionId)
            }
        }
    }
    // News of another session, unless its row is on screen: the same banner, after any other.
    LaunchedEffect(waiting) {
        waiting.news.buffer(Channel.UNLIMITED).collect { news ->
            snapshotFlow { !guard.open && cue.currentSnackbarData == null }.first { it }
            fun unseen(st: dev.pooltime.core.repo.SessionsState) =
                st.snapshot?.let { it.sessions + it.offlineSessions }?.firstOrNull { it.sessionId == news.sessionId }?.news?.let { !it.seen && it.at == news.at } == true
            if (!unseen(sessions.state.value) || waiting.viewing == news.sessionId || news.sessionId in reader.listed) return@collect
            haptics.confirm()
            // Seen in another view meanwhile: it goes.
            if (banner(NewsVisuals(news)) { !unseen(it) }) {
                reader.saw(news.sessionId, news.at)
                nav = nav.openSession(news.sessionId)
            }
        }
    }
    // A started session: where the server put it and why, over the list (with its warning, when
    // every machine was short, for longer).
    val scope = androidx.compose.runtime.rememberCoroutineScope()
    fun showStarted(started: dev.pooltime.core.vm.Started) {
        if (!guard.open) cue.currentSnackbarData?.dismiss()
        scope.launch {
            val text = listOfNotNull(started.headline, started.warning).joinToString("\n")
            val r = cue.showSnackbar(
                text,
                actionLabel = started.sessionId?.let { "Open" },
                withDismissAction = true,
                duration = if (started.warning != null) SnackbarDuration.Long else SnackbarDuration.Short,
            )
            val id = started.sessionId
            if (r == SnackbarResult.ActionPerformed && id != null) nav = nav.openSession(id)
        }
    }
    // Remote push: keep this device's token registered with the fleet server (inert without Firebase).
    val push = koinInject<dev.pooltime.core.push.PushRegistrar>()
    LaunchedEffect(push) {
        push.start()
        sessions.state.map { it.link == dev.pooltime.core.repo.Link.Live }.distinctUntilChanged().collect { if (it) push.retry() }
    }
    val inUse = koinInject<dev.pooltime.core.push.InUse>()
    LaunchedEffect(inUse) { inUse.start() }
    LaunchedEffect(settings.notifications) { if (settings.notifications) askPermission() }
    // A tapped notification opens its session over the list (back returns to the list, D48).
    val openSession by DeepLinks.session.collectAsStateWithLifecycle()
    LaunchedEffect(openSession) {
        openSession?.let {
            nav = nav.openSession(it)
            DeepLinks.consumeSession()
        }
    }

    // App shortcuts / quick actions, and things shared into the app (D60): a new session or chat,
    // with what was shared already in its composer.
    val chat = koinInject<ChatRepository>()
    fun newChat(): String = chat.newConversation(chat.lastModel ?: FALLBACK_MODEL)
    fun start(target: NewTarget, shared: Shared?) {
        when (target) {
            NewTarget.Session -> {
                shared?.let { drafts.replace(DraftKeys.NEW_SESSION, drafts.load(DraftKeys.NEW_SESSION).withShared(it, session = true)) }
                drafts.flush()
                go(Route.NewSession)
            }
            NewTarget.Chat -> {
                val id = newChat()
                shared?.let { drafts.update(DraftKeys.chat(id), drafts.load(DraftKeys.chat(id)).withShared(it, session = false)) }
                drafts.flush()
                go(Route.Chat(id))
            }
        }
    }
    val target by Incoming.target.collectAsStateWithLifecycle()
    LaunchedEffect(target) {
        target?.let {
            start(it, null)
            Incoming.consumeTarget()
        }
    }
    // A shared file (not an image) goes to an existing session's folder: its upload starts there,
    // and the session opens with whatever text came with it in its composer.
    val uploads = koinInject<dev.pooltime.core.upload.Uploads>()
    fun shareToSession(id: String, s: Shared) {
        // The session's open screen takes it when there is one (its composer would overwrite the draft).
        uploads.of(id).share(s)
        nav = nav.openSession(id)
    }
    val shared by Incoming.shared.collectAsStateWithLifecycle()
    val shareState by sessions.state.collectAsStateWithLifecycle()
    shared?.let { s ->
        ShareChooser(
            shared = s,
            targets = if (s.files.isEmpty()) emptyList() else dev.pooltime.core.upload.uploadTargets(shareState.snapshot),
            onPick = {
                start(it, s)
                Incoming.consumeShared()
            },
            onSession = {
                shareToSession(it, s)
                Incoming.consumeShared()
            },
            onDismiss = Incoming::consumeShared,
        )
    }

    // The switcher's badge: how many sessions wait for you.
    val sessionsState by sessions.state.collectAsStateWithLifecycle()
    // Sessions with a board have the whole window: their list and question stand side by side there.
    // One a snapshot doesn't have (its machine is away) stays as it was.
    val lastBoards = remember { arrayOf(emptySet<String>()) }
    val known = koinInject<dev.pooltime.core.lists.Assistants>()
    val assistants by known.state.collectAsStateWithLifecycle()
    val settingUp by known.settingUp.collectAsStateWithLifecycle()
    val lists = koinInject<dev.pooltime.core.lists.Lists>()
    LifecycleStartEffect(lists) {
        lists.watch(list = false)
        onStopOrDispose { lists.unwatch(list = false) }
    }
    val boards = remember(sessionsState.snapshot, assistants, settingUp) {
        val all = sessionsState.snapshot?.let { it.sessions + it.offlineSessions }.orEmpty()
        val ids = all.mapTo(HashSet()) { it.sessionId }
        (lastBoards[0].filter { it !in ids } + all.filter { boardOf(it) != null }.map { it.sessionId } + assistants.map { it.id } + settingUp.map { it.id }).toSet().also { lastBoards[0] = it }
    }
    val needsInput = remember(sessionsState.snapshot, assistants) { sessionsState.snapshot?.let { counts(it, assistants).blocked } ?: 0 }
    fun select(t: Tab) {
        nav = nav.select(t)
    }

    val provider: (Route) -> NavEntry<Route> = entryProvider {
        entry<Route.Sessions>(metadata = Panes.sessions) {
            TabFrame(Tab.Sessions, ::select, needsInput) {
                SessionsScreen(
                    selectedId = nav.openSessionId,
                    onOpen = { go(Route.Session(it.sessionId)) },
                    onAnswer = { go(Route.Answers) },
                    onSetUp = { project, profile -> go(Route.SetUp(project, profile)) },
                    onNew = { go(Route.NewSession) },
                    onSettings = { go(Route.Settings) },
                )
            }
        }
        entry<Route.Session>(metadata = { r -> if (r.id in boards) emptyMap() else Panes.session }) { r ->
            val onFile = { machine: String, path: String, session: String -> go(Route.File(machine, path, session, over = if (session == r.id) "" else r.id)) }
            val onPort = { machine: String, port: Int -> go(Route.Browser(machine, r.id, port)) }
            val onSession = { id: String -> nav = nav.openSessionFrom(id) }
            val up = settingUp.firstOrNull { it.goesBy(r.id) }
            // Approved, it is an assistant, in the same place.
            if (up != null) SetUpPageScreen(up, ::back, onAgain = { nav = nav.replace(r, Route.SetUp(up.list.project, up.list.profile)) }, onStop = ::back)
            else if (assistants.any { it.goesBy(r.id) }) AssistantScreen(r.id, answering = false, ::back, onFile, onPort, onSession)
            else SessionDetailScreen(r.id, ::back, onFile, onPort, onSession)
        }
        entry<Route.SetUp> { r -> SetUpScreen(r.project, r.profile, onClose = ::back, onOpen = { nav = nav.replace(r, Route.Session(it)) }) }
        entry<Route.Answers> {
            AssistantScreen(
                "", answering = true, ::back,
                onOpenFile = { machine, path, session -> go(Route.File(machine, path, session)) },
                onOpenPort = { machine, port -> go(Route.Browser(machine, "", port)) },
                onOpenSession = { nav = nav.openSessionFrom(it) },
            )
        }
        // Full screen: a page wants the whole width.
        entry<Route.Browser> { r -> BrowserScreen(r.machine, r.session, r.port, onBack = ::back) }
        entry<Route.File>(metadata = { r -> if (r.from in boards) emptyMap() else Panes.file }) { r ->
            FileViewerScreen(r.machine, r.path, r.session, onBack = ::back, onOpenFile = { go(r.copy(path = it)) })
        }
        entry<Route.NewSession> {
            NewSessionScreen(onClose = ::back, onStarted = { started ->
                back()
                showStarted(started)
            })
        }
        entry<Route.Settings> { SettingsScreen(onBack = ::back, onNotifications = { go(Route.NotificationSettings) }) }
        entry<Route.NotificationSettings> { dev.pooltime.ui.screens.NotificationSettingsScreen(onBack = ::back) }
        entry<Route.Chats>(metadata = Panes.chats) {
            TabFrame(Tab.Chat, ::select, needsInput) {
                ChatListScreen(selectedId = nav.openChatId, onOpen = { go(Route.Chat(it)) })
            }
        }
        entry<Route.Chat>(metadata = Panes.chat) { r ->
            ChatScreen(r.id, onBack = ::back)
        }
        entry<Route.Pool> { TabFrame(Tab.Pool, ::select, needsInput) { PoolScreen() } }
    }

    // The visible stack in the log (route kinds only), so a scripted back walk can check where it is.
    LaunchedEffect(nav) { dev.pooltime.core.util.debugLog("nav: " + nav.visible.joinToString(" > ") { it::class.simpleName ?: "?" }) }

    // No rail on wide windows (it took width from the list and the session): each tab's top-level
    // screen carries the switcher under it (TabFrame), on a phone and beside a session alike.
    // The list and the detail side by side get a handle between them to drag (and double tap).
    val split = rememberResizableSplit()
    CompositionLocalProvider(LocalNewsReader provides reader, LocalPromptGuard provides guard) {
        Box(Modifier.fillMaxSize().background(MaterialTheme.colorScheme.background).readsNews(reader)) {
            AppNavDisplay(nav, onBack = ::back, split = split, provider = provider)
            // Without its host a banner's time stands still: it is back, all of it, once the prompt is gone.
            Column(Modifier.align(Alignment.TopCenter).statusBarsPadding().padding(top = 56.dp)) {
                TurnedHost()
                if (!guard.open) SnackbarHost(cue, Modifier.testTag(WAITING_CUE).floats()) { Cue(it) }
            }
        }
    }
}

/**
 * What became of pausing an assistant or turning it off: over whatever screen there is then, as the
 * answer takes up to a minute. What didn't go as pressed stays until its owner says so.
 */
@Composable
private fun TurnedHost() {
    val turns = koinInject<Turns>()
    val state by turns.state.collectAsStateWithLifecycle()
    val host = remember { SnackbarHostState() }
    val said = state.said
    LaunchedEffect(said) {
        if (said == null) return@LaunchedEffect
        host.showSnackbar(said.text, actionLabel = "OK".takeIf { said.trouble }, duration = if (said.trouble) SnackbarDuration.Indefinite else SnackbarDuration.Long)
        turns.heard(said)
    }
    SnackbarHost(host, Modifier.testTag(TURNED).floats())
}

/** Test tag: what is said of an assistant that was paused, resumed or turned off. */
const val TURNED = "turned"

/**
 * Something was shared into the app: start a session or a chat with it, or, for files that are not
 * images (a video, say), upload them to one of the [targets] sessions.
 */
@Composable
private fun ShareChooser(
    shared: Shared,
    targets: List<dev.pooltime.core.proto.FleetSession>,
    onPick: (NewTarget) -> Unit,
    onSession: (String) -> Unit,
    onDismiss: () -> Unit,
) {
    val files = shared.files
    val what = buildList {
        if (shared.text.isNotBlank()) add(shared.text.lineSequence().first().take(80))
        if (shared.images.isNotEmpty()) add(if (shared.images.size == 1) "1 image" else "${shared.images.size} images")
        if (files.isNotEmpty()) add(if (files.size == 1) files[0].name else "${files.size} files")
    }.joinToString(" · ")
    // The choices are full-width buttons in the body: three buttons in the dialog's button row
    // overflow it at a large font scale.
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(if (files.isEmpty()) "Share to pooltime" else "Upload to a session") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(Spacing.s)) {
                Text(what, maxLines = 3, overflow = TextOverflow.Ellipsis)
                Spacer(Modifier.height(Spacing.xs))
                if (files.isEmpty()) {
                    FilledTonalButton(onClick = { onPick(NewTarget.Chat) }, modifier = Modifier.fillMaxWidth()) { Text("New chat") }
                    FilledTonalButton(onClick = { onPick(NewTarget.Session) }, modifier = Modifier.fillMaxWidth()) { Text("New session") }
                } else if (targets.isEmpty()) {
                    Text(
                        "No session can take files: a session's machine and the fleet server both need a pooltime that takes uploads.",
                        style = MaterialTheme.typography.bodySmall,
                    )
                } else {
                    Text("Files go to the session's folder (up to 100 MiB each).", style = MaterialTheme.typography.bodySmall)
                    androidx.compose.foundation.lazy.LazyColumn(Modifier.heightIn(max = 320.dp), verticalArrangement = Arrangement.spacedBy(Spacing.xs)) {
                        items(targets.size) { i ->
                            val t = targets[i]
                            FilledTonalButton(onClick = { onSession(t.sessionId) }, modifier = Modifier.fillMaxWidth()) {
                                Text("${t.name.ifBlank { t.sessionId.take(8) }} · ${t.machine}", maxLines = 1, overflow = TextOverflow.Ellipsis)
                            }
                        }
                    }
                }
            }
        },
        confirmButton = {},
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancel") } },
    )
}

/** The banner shown in the app for a session that starts waiting (instead of a notification). */
const val WAITING_CUE = "waiting-cue"
