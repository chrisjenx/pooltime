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
)

/** Small app preferences that change the UI live. */
class SettingsRepository(private val prefs: Preferences) {
    private val _settings = MutableStateFlow(
        AppSettings(
            theme = prefs.get("theme")?.let { t -> ThemeMode.entries.firstOrNull { it.name == t } } ?: ThemeMode.System,
            haptics = prefs.get("haptics") != "off",
            notifications = prefs.get("notifications") != "off",
            voice = prefs.get("voice")?.let { v -> VoiceInput.entries.firstOrNull { it.name == v } } ?: VoiceInput.Keyboard,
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
}
