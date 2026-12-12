package dev.pooltime.ui

import dev.pooltime.ui.components.imeVisible
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.AccountCircle
import androidx.compose.material.icons.filled.Email
import androidx.compose.material.icons.filled.List
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.material3.FilledTonalButton
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import dev.pooltime.ui.theme.Spacing
import androidx.compose.material3.adaptive.ExperimentalMaterial3AdaptiveApi
import androidx.compose.material3.adaptive.currentWindowAdaptiveInfo
import androidx.compose.material3.adaptive.navigation3.ListDetailSceneStrategy
import androidx.compose.material3.adaptive.navigation3.rememberListDetailSceneStrategy
import androidx.compose.material3.adaptive.navigationsuite.NavigationSuiteScaffold
import androidx.compose.material3.adaptive.navigationsuite.NavigationSuiteScaffoldDefaults
import androidx.compose.material3.adaptive.navigationsuite.NavigationSuiteType
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.Saver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.lifecycle.compose.LifecycleStartEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.navigation3.rememberViewModelStoreNavEntryDecorator
import androidx.navigation3.runtime.NavEntry
import androidx.navigation3.runtime.entryProvider
import androidx.navigation3.runtime.rememberDecoratedNavEntries
import androidx.navigation3.runtime.rememberSaveableStateHolderNavEntryDecorator
import androidx.navigation3.ui.NavDisplay
import androidx.window.core.layout.WindowSizeClass
import dev.pooltime.core.DeepLinks
import dev.pooltime.core.Incoming
import dev.pooltime.core.NewTarget
import dev.pooltime.core.Shared
import dev.pooltime.core.chat.ChatRepository
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.withShared
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.nav.NavState
import dev.pooltime.core.nav.Route
import dev.pooltime.core.nav.Tab
import dev.pooltime.core.notify.WaitingNotifications
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.repo.SettingsRepository
import dev.pooltime.ui.components.DetailPlaceholder
import dev.pooltime.ui.components.rememberResizableSplit
import dev.pooltime.ui.platform.rememberNotificationPermission
import dev.pooltime.ui.screens.ChatListScreen
import dev.pooltime.ui.screens.ChatScreen
import dev.pooltime.ui.screens.FileViewerScreen
import dev.pooltime.ui.screens.NewSessionScreen
import dev.pooltime.ui.screens.OnboardingScreen
import dev.pooltime.ui.screens.PoolScreen
import dev.pooltime.ui.screens.SessionDetailScreen
import dev.pooltime.ui.screens.SessionsScreen
import dev.pooltime.ui.screens.SettingsScreen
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

private const val SESSIONS_SCENE = "sessions"
private const val CHATS_SCENE = "chats"
private const val FALLBACK_MODEL = "claude-sonnet-4-5"

@OptIn(ExperimentalMaterial3AdaptiveApi::class)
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
    LifecycleStartEffect(sessions) {
        sessions.start()
        onStopOrDispose {
            sessions.stop()
            drafts.flush()
        }
    }
    // "Started waiting" notifications follow the same stream; permission is asked once, up front.
    val waiting = koinInject<WaitingNotifications>()
    val settings by koinInject<SettingsRepository>().settings.collectAsStateWithLifecycle()
    val askPermission = rememberNotificationPermission()
    LaunchedEffect(waiting) { waiting.start() }
    // Remote push: keep this device's token registered with the fleet server (inert without Firebase).
    val push = koinInject<dev.pooltime.core.push.PushRegistrar>()
    LaunchedEffect(push) { push.start() }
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
                shared?.let { drafts.update(DraftKeys.NEW_SESSION, drafts.load(DraftKeys.NEW_SESSION).withShared(it, session = true)) }
                drafts.flush()
                // A fresh entry, so an open new-session screen reloads its draft.
                nav = (nav.visible.lastOrNull() as? Route.NewSession)?.let { nav.back() ?: nav } ?: nav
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
    val shared by Incoming.shared.collectAsStateWithLifecycle()
    shared?.let { s ->
        ShareChooser(
            shared = s,
            onPick = {
                start(it, s)
                Incoming.consumeShared()
            },
            onDismiss = Incoming::consumeShared,
        )
    }

    val provider: (Route) -> NavEntry<Route> = entryProvider {
        entry<Route.Sessions>(
            metadata = ListDetailSceneStrategy.listPane(SESSIONS_SCENE) { DetailPlaceholder("Pick a session to read it here") },
        ) {
            SessionsScreen(
                selectedId = nav.openSessionId,
                onOpen = { go(Route.Session(it.sessionId)) },
                onNew = { go(Route.NewSession) },
                onSettings = { go(Route.Settings) },
            )
        }
        entry<Route.Session>(metadata = ListDetailSceneStrategy.detailPane(SESSIONS_SCENE)) { r ->
            SessionDetailScreen(r.id, onBack = ::back, onOpenFile = { machine, path -> go(Route.File(machine, path)) })
        }
        entry<Route.File>(metadata = ListDetailSceneStrategy.extraPane(SESSIONS_SCENE)) { r ->
            FileViewerScreen(r.machine, r.path, onBack = ::back, onOpenFile = { go(Route.File(r.machine, it)) })
        }
        entry<Route.NewSession> { NewSessionScreen(onClose = ::back, onStarted = { back() }) }
        entry<Route.Settings> { SettingsScreen(onBack = ::back) }
        entry<Route.Chats>(
            metadata = ListDetailSceneStrategy.listPane(CHATS_SCENE) { DetailPlaceholder("Pick a conversation, or start a new one") },
        ) {
            ChatListScreen(selectedId = nav.openChatId, onOpen = { go(Route.Chat(it)) })
        }
        entry<Route.Chat>(metadata = ListDetailSceneStrategy.detailPane(CHATS_SCENE)) { r ->
            ChatScreen(r.id, onBack = ::back)
        }
        entry<Route.Pool> { PoolScreen() }
    }

    // Each tab's stack is decorated on its own, so switching tabs keeps the other tabs' scroll
    // positions, text and ViewModels (they stay "in the back stack" for the decorators).
    val decorated = Tab.entries.associateWith { tab ->
        rememberDecoratedNavEntries(
            backStack = nav.stack(tab),
            entryDecorators = listOf(
                rememberSaveableStateHolderNavEntryDecorator(),
                rememberViewModelStoreNavEntryDecorator(),
            ),
            entryProvider = provider,
        )
    }
    val shown = if (nav.tab == NavState.START) decorated.getValue(NavState.START) else decorated.getValue(NavState.START) + decorated.getValue(nav.tab)

    // The visible stack in the log (route kinds only), so a scripted back walk can check where it is.
    LaunchedEffect(nav) { dev.pooltime.core.util.debugLog("nav: " + nav.visible.joinToString(" > ") { it::class.simpleName ?: "?" }) }

    val info = currentWindowAdaptiveInfo()
    val wide = info.windowSizeClass.isWidthAtLeastBreakpoint(WindowSizeClass.WIDTH_DP_MEDIUM_LOWER_BOUND)
    val short = !info.windowSizeClass.isHeightAtLeastBreakpoint(WindowSizeClass.HEIGHT_DP_MEDIUM_LOWER_BOUND)
    val top = nav.visible.last()
    val atRoot = Tab.entries.any { it.root == top }
    // Phones: tabs on the top-level screens only, and not while typing. Wide windows: a rail, always.
    // A phone in landscape (wide but short) gets the rail too: a bottom bar there takes a fifth of
    // the height from the list and the conversation. Tabletop keeps Material's choice.
    val chrome = when {
        wide && short && !info.windowPosture.isTabletop -> NavigationSuiteType.NavigationRail
        wide -> NavigationSuiteScaffoldDefaults.calculateFromAdaptiveInfo(info)
        atRoot && !imeVisible() -> NavigationSuiteType.NavigationBar
        else -> NavigationSuiteType.None
    }
    // The list and the detail side by side get a handle between them to drag (and double tap).
    val split = rememberResizableSplit()
    NavigationSuiteScaffold(
        navigationSuiteItems = {
            for (t in Tab.entries) {
                item(
                    selected = nav.tab == t,
                    onClick = { nav = nav.select(t) },
                    icon = { Icon(tabIcon(t), null) },
                    label = { Text(tabLabel(t)) },
                )
            }
        },
        layoutType = chrome,
        containerColor = MaterialTheme.colorScheme.background,
    ) {
        NavDisplay(
            entries = shown,
            sceneStrategies = listOf(
                rememberListDetailSceneStrategy(paneExpansionDragHandle = split.handle, paneExpansionState = split.state),
            ),
            onBack = ::back,
        )
    }
}

private fun tabLabel(t: Tab) = when (t) {
    Tab.Sessions -> "Sessions"
    Tab.Chat -> "Chat"
    Tab.Pool -> "Pool"
}

private fun tabIcon(t: Tab) = when (t) {
    Tab.Sessions -> Icons.Default.List
    Tab.Chat -> Icons.Default.Email
    Tab.Pool -> Icons.Default.AccountCircle
}

/** Something was shared into the app: start a session or a chat with it. */
@Composable
private fun ShareChooser(shared: Shared, onPick: (NewTarget) -> Unit, onDismiss: () -> Unit) {
    val what = buildList {
        if (shared.text.isNotBlank()) add(shared.text.lineSequence().first().take(80))
        if (shared.images.isNotEmpty()) add(if (shared.images.size == 1) "1 image" else "${shared.images.size} images")
    }.joinToString(" · ")
    // The two choices are full-width buttons in the body: three buttons in the dialog's button row
    // overflow it at a large font scale.
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Share to pooltime") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(Spacing.s)) {
                Text(what, maxLines = 3, overflow = TextOverflow.Ellipsis)
                Spacer(Modifier.height(Spacing.xs))
                FilledTonalButton(onClick = { onPick(NewTarget.Chat) }, modifier = Modifier.fillMaxWidth()) { Text("New chat") }
                FilledTonalButton(onClick = { onPick(NewTarget.Session) }, modifier = Modifier.fillMaxWidth()) { Text("New session") }
            }
        },
        confirmButton = {},
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancel") } },
    )
}
