package dev.pooltime.ui

import androidx.compose.runtime.Composable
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
    NavHost(nav, startDestination = SessionsRoute) {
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
    }
}
