package dev.pooltime.core.vm

import androidx.lifecycle.ViewModel
import dev.pooltime.core.repo.AppSettings
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.repo.SettingsRepository
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.store.Credentials
import kotlinx.coroutines.flow.StateFlow

class SettingsViewModel(
    private val connection: ConnectionRepository,
    private val sessions: SessionsRepository,
    private val settingsRepo: SettingsRepository,
    private val chat: dev.pooltime.core.chat.ChatRepository,
    private val drafts: dev.pooltime.core.drafts.DraftStore,
) : ViewModel() {
    val credentials: StateFlow<Credentials?> = connection.credentials
    val settings: StateFlow<AppSettings> = settingsRepo.settings

    fun setTheme(t: ThemeMode) = settingsRepo.setTheme(t)
    fun setHaptics(on: Boolean) = settingsRepo.setHaptics(on)
    fun setNotifications(on: Boolean) = settingsRepo.setNotifications(on)

    /** Forget the token and the fleet (and everything kept from it: the cached session list and
     *  the chat history and drafts); the app returns to the join screen. */
    fun leave() {
        sessions.reset()
        chat.clearAll()
        drafts.clearAll()
        connection.leave()
    }
}
