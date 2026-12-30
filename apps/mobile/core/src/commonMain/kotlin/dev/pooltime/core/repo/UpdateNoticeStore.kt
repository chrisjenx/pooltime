package dev.pooltime.core.repo

import dev.pooltime.core.proto.UpdateProblem
import dev.pooltime.core.store.Preferences
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow

/** The failed update whose banner was dismissed on this device: another one, or a change of it, shows again. */
class UpdateNoticeStore(private val prefs: Preferences) {
    private val _dismissed = MutableStateFlow(prefs.get(KEY))
    val dismissed: StateFlow<String?> = _dismissed

    fun dismiss(p: UpdateProblem) {
        prefs.set(KEY, id(p))
        _dismissed.value = id(p)
    }

    companion object {
        private const val KEY = "update.dismissed"

        fun id(p: UpdateProblem) = "${p.machine} ${p.version} ${if (p.offline) "offline" else "failed"}"
    }
}
