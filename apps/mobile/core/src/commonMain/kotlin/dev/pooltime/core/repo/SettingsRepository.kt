package dev.pooltime.core.repo

import dev.pooltime.core.store.Preferences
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

data class AppSettings(
    val theme: ThemeMode = ThemeMode.System,
    val haptics: Boolean = true,
    val notifications: Boolean = true,
    val voice: VoiceInput = VoiceInput.Keyboard,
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
            voice = prefs.get("voice")?.let { v -> VoiceInput.entries.firstOrNull { it.name == v } } ?: VoiceInput.Keyboard,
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
    }
}
