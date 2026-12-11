package dev.pooltime.ui

import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Email
import androidx.compose.material.icons.filled.List
import androidx.compose.material.icons.filled.AccountCircle
import androidx.compose.material3.Icon
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.navigation.NavDestination.Companion.hasRoute
import androidx.navigation.compose.currentBackStackEntryAsState
import dev.pooltime.ui.screens.ChatListScreen
import dev.pooltime.ui.screens.ChatScreen
import dev.pooltime.ui.screens.PoolScreen
import dev.pooltime.ui.platform.rememberNotificationPermission
import dev.pooltime.core.DeepLinks
import dev.pooltime.core.notify.WaitingNotifications
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.navigation.compose.NavHost
import androidx.navigation.compose.composable
import androidx.navigation.compose.rememberNavController
import androidx.navigation.toRoute
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.SettingsRepository
import dev.pooltime.core.repo.SessionsRepository
import androidx.lifecycle.compose.LifecycleStartEffect
import dev.pooltime.ui.screens.FileViewerScreen
import dev.pooltime.ui.screens.NewSessionScreen
import dev.pooltime.ui.screens.OnboardingScreen
import dev.pooltime.ui.screens.SessionDetailScreen
import dev.pooltime.ui.screens.SessionsScreen
import dev.pooltime.ui.screens.SettingsScreen
import dev.pooltime.ui.theme.PooltimeTheme
import kotlinx.serialization.Serializable
import org.koin.compose.koinInject

@Serializable
object SessionsRoute

@Serializable
data class SessionRoute(val id: String)

@Serializable
data class FileRoute(val machine: String, val path: String)

@Serializable
object NewSessionRoute

@Serializable
object SettingsRoute

@Serializable
object ChatListRoute

@Serializable
data class ChatRoute(val id: String)

@Serializable
object PoolRoute

/** The whole app: the join screen until this device has credentials, then the fleet. */
@Composable
fun PooltimeApp() {
    val settings by koinInject<SettingsRepository>().settings.collectAsStateWithLifecycle()
    val creds by koinInject<ConnectionRepository>().credentials.collectAsStateWithLifecycle()
    PooltimeTheme(settings.theme) {
        if (creds == null) OnboardingScreen() else Main()
    }
}

@Composable
private fun Main() {
    val nav = rememberNavController()
    // The live stream follows the app: paused in the background, resumed (with a fresh snapshot,
    // which every connect starts with) in the foreground.
    val sessions = koinInject<SessionsRepository>()
    LifecycleStartEffect(sessions) {
        sessions.start()
        onStopOrDispose { sessions.stop() }
    }
    // "Started waiting" notifications follow the same stream; permission is asked once, up front.
    val waiting = koinInject<WaitingNotifications>()
    val settings by koinInject<SettingsRepository>().settings.collectAsStateWithLifecycle()
    val askPermission = rememberNotificationPermission()
    LaunchedEffect(waiting) { waiting.start() }
    LaunchedEffect(settings.notifications) { if (settings.notifications) askPermission() }
    // A tapped notification opens its session.
    val openSession by DeepLinks.session.collectAsStateWithLifecycle()
    LaunchedEffect(openSession) {
        openSession?.let {
            nav.navigate(SessionRoute(it)) { launchSingleTop = true }
            DeepLinks.consumeSession()
        }
    }
    val entry by nav.currentBackStackEntryAsState()
    val dest = entry?.destination
    val onSessions = dest?.hasRoute<SessionsRoute>() == true
    val onChat = dest?.hasRoute<ChatListRoute>() == true
    val onPool = dest?.hasRoute<PoolRoute>() == true
    Scaffold(
        bottomBar = {
            // Tabs on the top-level screens only; detail screens use the whole height.
            if (onSessions || onChat || onPool) {
                NavigationBar {
                    NavigationBarItem(onSessions, { if (!onSessions) nav.navigate(SessionsRoute) { popUpTo(SessionsRoute) { inclusive = true } } }, { Icon(Icons.Default.List, null) }, label = { Text("Sessions") })
                    NavigationBarItem(onChat, { if (!onChat) nav.navigate(ChatListRoute) { popUpTo(SessionsRoute) } }, { Icon(Icons.Default.Email, null) }, label = { Text("Chat") })
                    NavigationBarItem(onPool, { if (!onPool) nav.navigate(PoolRoute) { popUpTo(SessionsRoute) } }, { Icon(Icons.Default.AccountCircle, null) }, label = { Text("Pool") })
                }
            }
        },
        contentWindowInsets = WindowInsets(0),
    ) { pad ->
    NavHost(nav, startDestination = SessionsRoute, modifier = Modifier.padding(pad)) {
        composable<SessionsRoute> {
            SessionsScreen(
                onOpen = { nav.navigate(SessionRoute(it.sessionId)) },
                onNew = { nav.navigate(NewSessionRoute) },
                onSettings = { nav.navigate(SettingsRoute) },
            )
        }
        composable<SessionRoute> { entry ->
            SessionDetailScreen(
                entry.toRoute<SessionRoute>().id,
                onBack = { nav.popBackStack() },
                onOpenFile = { machine, path -> nav.navigate(FileRoute(machine, path)) },
            )
        }
        composable<FileRoute> { entry ->
            val r = entry.toRoute<FileRoute>()
            FileViewerScreen(r.machine, r.path, onBack = { nav.popBackStack() }, onOpenFile = { nav.navigate(FileRoute(r.machine, it)) })
        }
        composable<NewSessionRoute> {
            NewSessionScreen(onClose = { nav.popBackStack() }, onStarted = { nav.popBackStack() })
        }
        composable<SettingsRoute> { SettingsScreen(onBack = { nav.popBackStack() }) }
        composable<ChatListRoute> { ChatListScreen(onOpen = { nav.navigate(ChatRoute(it)) }) }
        composable<ChatRoute> { e -> ChatScreen(e.toRoute<ChatRoute>().id, onBack = { nav.popBackStack() }) }
        composable<PoolRoute> { PoolScreen() }
    }
    }
}
