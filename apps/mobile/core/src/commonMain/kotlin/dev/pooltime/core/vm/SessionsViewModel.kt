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
import dev.pooltime.core.sessions.freeze
import dev.pooltime.core.sessions.sections
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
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
    /** Showing the device's cached snapshot until the server answers. */
    val cached: Boolean = false,
    /** Unix ms of the snapshot shown (for measuring push-to-screen latency). */
    val updatedAt: Long? = null,
)

private data class ListPrefs(
    val mode: ViewMode = ViewMode.State,
    val query: String = "",
    val collapsed: Set<String> = emptySet(),
    val refreshing: Boolean = false,
)

class SessionsViewModel(private val repo: SessionsRepository) : ViewModel() {
    private val prefs = MutableStateFlow(ListPrefs())
    private val _messages = MutableSharedFlow<String>(extraBufferCapacity = 4)

    /** One-off messages for a snackbar (command results and failures). */
    val messages: SharedFlow<String> = _messages

    /** True while a finger is on the list, it scrolls, or did so in the last [THAW_MS] (D50). */
    private val holding = MutableStateFlow(false)
    private var thaw: Job? = null
    private var shown: List<Section> = emptyList()
    private var shownFor: Triple<ViewMode, String, Set<String>>? = null

    val ui: StateFlow<SessionsUi> = combine(repo.state, prefs, holding) { s, p, hold ->
        val snap = s.snapshot
        val fresh = snap?.let { sections(it, Filter.parse(p.query), p.mode) }.orEmpty()
        // Rows never move under the finger: frozen, the shown layout stays and only row data updates.
        // A change the user made (grouping, search) always applies at once.
        val key = Triple(p.mode, p.query, p.collapsed)
        val secs = freeze(shown, fresh, frozen = hold && key == shownFor)
        shown = secs
        shownFor = key
        SessionsUi(
            sections = secs,
            counts = snap?.let(::counts) ?: Counts(),
            link = s.link,
            loaded = snap != null,
            mode = p.mode,
            query = p.query,
            collapsed = p.collapsed,
            refreshing = p.refreshing,
            machinesOnline = snap?.machines?.count { it.online } ?: 0,
            machinesTotal = snap?.machines?.size ?: 0,
            cached = s.cached,
            updatedAt = s.updatedAt,
        )
    }.stateIn(viewModelScope, SharingStarted.Eagerly, SessionsUi())

    init {
        repo.start()
    }

    /**
     * The list is being touched or scrolled ([active]), or was released: the order freezes at once
     * and thaws [THAW_MS] after the last release, so a tap lands on the row that was on screen.
     */
    fun onListInteraction(active: Boolean) {
        thaw?.cancel()
        if (active) {
            holding.value = true
        } else {
            thaw = viewModelScope.launch {
                delay(THAW_MS)
                holding.value = false
            }
        }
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

    /** The row goes at once (the repository applies it); it comes back if the server refuses. */
    fun remove(s: FleetSession) = act("Removed ${s.name}") { repo.removeSession(s.sessionId) }

    companion object {
        const val THAW_MS = 1_500L
    }
}
