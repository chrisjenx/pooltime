package dev.pooltime.core.vm

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.sessions.Counts
import dev.pooltime.core.sessions.Filter
import dev.pooltime.core.sessions.Section
import dev.pooltime.core.sessions.ViewMode
import dev.pooltime.core.sessions.counts
import dev.pooltime.core.sessions.sections
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class SessionsUi(
    val sections: List<Section> = emptyList(),
    val counts: Counts = Counts(),
    val link: Link = Link.Idle,
    /** Whether any snapshot arrived yet (to tell "loading" from "no sessions"). */
    val loaded: Boolean = false,
    val mode: ViewMode = ViewMode.State,
    val query: String = "",
    val collapsed: Set<String> = emptySet(),
    val refreshing: Boolean = false,
    val machinesOnline: Int = 0,
    val machinesTotal: Int = 0,
)

private data class ListPrefs(
    val mode: ViewMode = ViewMode.State,
    val query: String = "",
    val collapsed: Set<String> = emptySet(),
    val refreshing: Boolean = false,
    val hidden: Set<String> = emptySet(),
)

class SessionsViewModel(private val repo: SessionsRepository) : ViewModel() {
    private val prefs = MutableStateFlow(ListPrefs())
    private val _messages = MutableSharedFlow<String>(extraBufferCapacity = 4)

    /** One-off messages for a snackbar (command results and failures). */
    val messages: SharedFlow<String> = _messages

    val ui: StateFlow<SessionsUi> = combine(repo.state, prefs) { s, p ->
        val snap = s.snapshot
        SessionsUi(
            sections = snap?.let { sections(it, Filter.parse(p.query), p.mode, p.hidden) }.orEmpty(),
            counts = snap?.let(::counts) ?: Counts(),
            link = s.link,
            loaded = snap != null,
            mode = p.mode,
            query = p.query,
            collapsed = p.collapsed,
            refreshing = p.refreshing,
            machinesOnline = snap?.machines?.count { it.online } ?: 0,
            machinesTotal = snap?.machines?.size ?: 0,
        )
    }.stateIn(viewModelScope, SharingStarted.Eagerly, SessionsUi())

    init {
        repo.start()
    }

    fun setMode(m: ViewMode) = prefs.update { it.copy(mode = m) }
    fun setQuery(q: String) = prefs.update { it.copy(query = q) }
    fun toggle(key: String) = prefs.update { it.copy(collapsed = if (key in it.collapsed) it.collapsed - key else it.collapsed + key) }

    fun refresh() {
        prefs.update { it.copy(refreshing = true) }
        viewModelScope.launch {
            try {
                repo.refresh()
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                _messages.tryEmit(e.message ?: "refresh failed")
            } finally {
                prefs.update { it.copy(refreshing = false) }
            }
        }
    }

    /** Make the stream try again now (after a failure the user may have fixed, such as the VPN). */
    fun reconnect() {
        repo.stop()
        repo.start()
    }

    private fun act(done: String, block: suspend () -> Unit) {
        viewModelScope.launch {
            try {
                block()
                _messages.tryEmit(done)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                _messages.tryEmit(e.message ?: "failed")
            }
        }
    }

    fun togglePin(s: FleetSession) = act(if (s.pinned) "Unpinned ${s.name}" else "Pinned ${s.name}") { repo.pin(s.sessionId, !s.pinned) }
    fun stop(s: FleetSession) = act("Stopped ${s.name}") { repo.stopSession(s.sessionId) }

    /** Removed rows vanish at once (as in `pooltime view`), and come back if the server refuses. */
    fun remove(s: FleetSession) {
        prefs.update { it.copy(hidden = it.hidden + s.sessionId) }
        viewModelScope.launch {
            try {
                repo.removeSession(s.sessionId)
                _messages.tryEmit("Removed ${s.name}")
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                prefs.update { it.copy(hidden = it.hidden - s.sessionId) }
                _messages.tryEmit(e.message ?: "remove failed")
            }
        }
    }
}
