package dev.pooltime.core.repo

import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.store.Preferences
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

enum class ThemeMode { System, Light, Dark }

/**
 * What the composer's mic does on Android. [Keyboard]: no mic of the app's own; the keyboard's mic
 * key dictates (Gboard's voice typing, where its Rambler mode lives: no app can start that from
 * outside the keyboard). [Builtin]: a mic button that opens the system speech recogniser.
 */
enum class VoiceInput { Keyboard, Builtin }

/**
 * What this phone wants to be notified of (Settings > Notifications). The fleet server keeps a copy
 * with the phone's push registration and sends only these. The JSON names are the server's.
 */
@Serializable
data class NotificationPrefs(
    @SerialName("needs_input") val needsInput: Boolean = true,
    val finished: Boolean = true,
    val reminders: Boolean = true,
    /** Minutes between reminders, one of [INTERVALS]; at most three per wait. */
    @SerialName("reminder_minutes") val reminderMinutes: Int = 15,
) {
    /** The reminder interval in minutes, or null when reminders are off. */
    val interval: Int? get() = reminderMinutes.takeIf { reminders }

    /** With reminders every [minutes], or off for null (the interval is kept for turning them on again). */
    fun withInterval(minutes: Int?): NotificationPrefs =
        if (minutes == null) copy(reminders = false) else copy(reminders = true, reminderMinutes = minutes)

    companion object {
        /** The intervals offered, in minutes (besides Off). */
        val INTERVALS = listOf(5, 10, 15, 30, 60)
    }
}

data class AppSettings(
    val theme: ThemeMode = ThemeMode.System,
    val haptics: Boolean = true,
    val notifications: Boolean = true,
    val notify: NotificationPrefs = NotificationPrefs(),
    val voice: VoiceInput = VoiceInput.Keyboard,
    /** The session list offers to set an assistant up. */
    val offersAssistant: Boolean = true,
    /** Machines whose HTML pages open with their scripts running ("Always for <machine>"). */
    val scriptMachines: Set<String> = emptySet(),
)

/** Small app preferences that change the UI live. */
class SettingsRepository(private val prefs: Preferences) {
    private val _settings = MutableStateFlow(
        AppSettings(
            theme = prefs.get("theme")?.let { t -> ThemeMode.entries.firstOrNull { it.name == t } } ?: ThemeMode.System,
            haptics = prefs.get("haptics") != "off",
            notifications = prefs.get("notifications") != "off",
            notify = prefs.get(NOTIFY)?.let { runCatching { FleetJson.decodeFromString(NotificationPrefs.serializer(), it) }.getOrNull() }
                ?: NotificationPrefs(),
            voice = prefs.get("voice")?.let { v -> VoiceInput.entries.firstOrNull { it.name == v } } ?: VoiceInput.Keyboard,
            offersAssistant = prefs.get("offers_assistant") != "off",
            scriptMachines = prefs.get(SCRIPT_MACHINES)?.split('\n')?.filter { it.isNotEmpty() }?.toSet().orEmpty(),
        ),
    )
    val settings: StateFlow<AppSettings> = _settings.asStateFlow()

    fun setTheme(t: ThemeMode) {
        prefs.set("theme", t.name)
        _settings.value = _settings.value.copy(theme = t)
    }

    fun setHaptics(on: Boolean) {
        prefs.set("haptics", if (on) "on" else "off")
        _settings.value = _settings.value.copy(haptics = on)
    }

    fun setNotifications(on: Boolean) {
        prefs.set("notifications", if (on) "on" else "off")
        _settings.value = _settings.value.copy(notifications = on)
    }

    fun setOffersAssistant(on: Boolean) {
        prefs.set("offers_assistant", if (on) "on" else "off")
        _settings.value = _settings.value.copy(offersAssistant = on)
    }

    fun setNotify(p: NotificationPrefs) {
        prefs.set(NOTIFY, FleetJson.encodeToString(NotificationPrefs.serializer(), p))
        _settings.value = _settings.value.copy(notify = p)
    }

    fun setVoice(v: VoiceInput) {
        prefs.set("voice", v.name)
        _settings.value = _settings.value.copy(voice = v)
    }

    /** Whether [machine]'s HTML pages open with their scripts running. */
    fun scriptsAlways(machine: String): Boolean = machine in _settings.value.scriptMachines

    /** Remembers (or forgets) running the scripts of [machine]'s pages. */
    fun setScriptsAlways(machine: String, on: Boolean) {
        val now = _settings.value.scriptMachines.let { if (on) it + machine else it - machine }
        // Machine names never hold a newline (they are host names).
        prefs.set(SCRIPT_MACHINES, now.sorted().joinToString("\n").ifEmpty { null })
        _settings.value = _settings.value.copy(scriptMachines = now)
    }

    /** Forgets every machine's choice (leaving the fleet). */
    fun clearScriptMachines() {
        prefs.set(SCRIPT_MACHINES, null)
        _settings.value = _settings.value.copy(scriptMachines = emptySet())
    }

    private companion object {
        const val SCRIPT_MACHINES = "scripts.machines"
        const val NOTIFY = "notify.prefs"
    }
}
