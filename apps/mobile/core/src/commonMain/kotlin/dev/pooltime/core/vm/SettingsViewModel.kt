package dev.pooltime.core.vm

import androidx.lifecycle.ViewModel
import dev.pooltime.core.repo.AppSettings
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.repo.SettingsRepository
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.store.Credentials
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.launch

class SettingsViewModel(
    private val connection: ConnectionRepository,
    private val sessions: SessionsRepository,
    private val settingsRepo: SettingsRepository,
    private val chat: dev.pooltime.core.chat.ChatRepository,
    private val drafts: dev.pooltime.core.drafts.DraftStore,
    private val pushRegistrar: dev.pooltime.core.push.PushRegistrar,
    private val appScope: kotlinx.coroutines.CoroutineScope,
    private val transcripts: dev.pooltime.core.repo.TranscriptCache,
    private val profileFilter: dev.pooltime.core.repo.ProfileFilterStore,
    private val outbox: dev.pooltime.core.outbox.Outbox,
    private val boards: dev.pooltime.core.board.Boards,
    private val lists: dev.pooltime.core.lists.Lists,
    private val listAnswers: dev.pooltime.core.lists.ListAnswers,
    private val needAnswers: dev.pooltime.core.needs.NeedAnswers,
    private val setUps: dev.pooltime.core.lists.SetUps,
    private val turns: dev.pooltime.core.lists.Turns,
) : ViewModel() {
    val push: StateFlow<dev.pooltime.core.push.PushStatus> = pushRegistrar.status

    fun retryPush() {
        appScope.launch { pushRegistrar.sync() }
    }

    val credentials: StateFlow<Credentials?> = connection.credentials
    val settings: StateFlow<AppSettings> = settingsRepo.settings

    fun setTheme(t: ThemeMode) = settingsRepo.setTheme(t)
    fun setHaptics(on: Boolean) = settingsRepo.setHaptics(on)
    fun setNotifications(on: Boolean) = settingsRepo.setNotifications(on)
    fun setOffersAssistant(on: Boolean) = settingsRepo.setOffersAssistant(on)
    fun setNotify(p: dev.pooltime.core.repo.NotificationPrefs) = settingsRepo.setNotify(p)
    fun setVoice(v: dev.pooltime.core.repo.VoiceInput) = settingsRepo.setVoice(v)
    fun setScriptsAlways(machine: String, on: Boolean) = settingsRepo.setScriptsAlways(machine, on)

    /** Forget the token and the fleet (and everything kept from it: the cached session list and
     *  the chat history and drafts); the app returns to the join screen. */
    fun leave() {
        // The server forgets this phone's push token first (it needs the token we are about to drop);
        // a server that cannot be reached does not keep the phone from leaving.
        appScope.launch {
            runCatching { kotlinx.coroutines.withTimeout(3_000) { pushRegistrar.unregisterNow() } }
            kotlinx.coroutines.withContext(kotlinx.coroutines.Dispatchers.Main) {
                sessions.reset()
                chat.clearAll()
                boards.clearAll()
                listAnswers.clearAll()
                needAnswers.clearAll()
                setUps.clearAll()
                turns.clearAll()
                lists.clearAll()
                drafts.clearAll()
                outbox.clearAll()
                transcripts.clearAll()
                settingsRepo.clearScriptMachines()
                profileFilter.forget()
                connection.leave()
            }
        }
    }
}
