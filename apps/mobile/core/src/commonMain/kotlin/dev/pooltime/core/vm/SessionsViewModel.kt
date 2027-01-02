package dev.pooltime.core.vm

import dev.pooltime.core.lists.Assistant
import dev.pooltime.core.lists.Begun
import dev.pooltime.core.lists.ListsState
import dev.pooltime.core.lists.SetUpsState
import dev.pooltime.core.lists.SettingUp
import dev.pooltime.core.repo.AppSettings
import dev.pooltime.core.repo.SettingsRepository
import dev.pooltime.core.lists.Given
import dev.pooltime.core.lists.ListAnswers
import dev.pooltime.core.model.modelPill

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.pooltime.core.outbox.KeptNote
import dev.pooltime.core.outbox.Outbox
import dev.pooltime.core.outbox.keptNotes
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.repo.Dismissals
import dev.pooltime.core.repo.Link
import dev.pooltime.core.proto.UpdateProblem
import dev.pooltime.core.repo.ProfileFilterStore
import dev.pooltime.core.repo.UpdateNoticeStore
import dev.pooltime.core.sessions.ProfileCount
import dev.pooltime.core.sessions.ProfileFilter
import dev.pooltime.core.sessions.cycleFilter
import dev.pooltime.core.sessions.effectiveFilter
import dev.pooltime.core.sessions.quickSwitchFilter
import dev.pooltime.core.sessions.profileCounts
import dev.pooltime.core.sessions.showsSwitcher
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.sessions.Counts
import dev.pooltime.core.sessions.Filter
import dev.pooltime.core.sessions.Group
import dev.pooltime.core.sessions.groupKey
import dev.pooltime.core.sessions.Section
import dev.pooltime.core.sessions.ViewMode
import dev.pooltime.core.sessions.counts
import dev.pooltime.core.sessions.freeze
import dev.pooltime.core.sessions.OfflineMark
import dev.pooltime.core.sessions.offlineMarks
import dev.pooltime.core.sessions.offlineMark
import dev.pooltime.core.sessions.offlineMessage
import dev.pooltime.core.util.nowMs
import dev.pooltime.core.sessions.sections
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class SessionsUi(
    /** The assistants of the profile shown, over everything else and in none of [sections]. */
    val assistants: List<Assistant> = emptyList(),
    /** Assistants that aren't approved yet. */
    val settingUp: List<SettingUp> = emptyList(),
    /** An assistant that is being started and has no list yet. */
    val begun: List<Begun> = emptyList(),
    /** Under them: to set one up. */
    val offer: SetUpOffer? = null,
    val sections: List<Section> = emptyList(),
    /** The counts of the sessions shown (the profile filter's). */
    val counts: Counts = Counts(),
    /** The counts of every profile's sessions, for the switcher's All. */
    val allCounts: Counts = Counts(),
    val link: Link = Link.Idle,
    /** Whether any snapshot arrived yet (to tell "loading" from "no sessions"). */
    val loaded: Boolean = false,
    val mode: ViewMode = ViewMode.State,
    val query: String = "",
    val collapsed: Set<String> = emptySet(),
    val refreshing: Boolean = false,
    val machinesOnline: Int = 0,
    val machinesTotal: Int = 0,
    /** Every machine, for the machines sheet. */
    val machines: List<MachineInfo> = emptyList(),
    /** The sessions of every profile, whatever is searched for: what the sheet names as using a machine. */
    val allSessions: List<FleetSession> = emptyList(),
    /** Showing the device's cached snapshot until the server answers. */
    val cached: Boolean = false,
    /** Unix ms of the snapshot shown (for measuring push-to-screen latency). */
    val updatedAt: Long? = null,
    /** The fleet's Claude Code profiles with their counts, for the switcher. */
    val profiles: List<ProfileCount> = emptyList(),
    /** The profile shown (All when the remembered one is gone or there is only one). */
    val filter: ProfileFilter = ProfileFilter.All,
    /** The profile chip is offered: more than one profile. */
    val showSwitcher: Boolean = false,
    /** Rows carry a profile tag: All, with more than one profile. */
    val tagRows: Boolean = false,
    /** The offline rows' marks (machine, since when, or reconnecting), by session id. */
    val offline: Map<String, OfflineMark> = emptyMap(),
    /** Model pills of rows whose model is off their profile's default ([modelPill]), by session id. */
    val modelPills: Map<String, String> = emptyMap(),
    /** The server keeps automated tags, so rows offer to set them. */
    val canAutomate: Boolean = false,
    /** An update that failed, until dismissed on this device. */
    val updateProblem: UpdateProblem? = null,
) {
    /** Their group has something in it. */
    val hasAssistants: Boolean get() = assistants.isNotEmpty() || settingUp.isNotEmpty() || begun.isNotEmpty() || offer != null
}

private val AUTOMATED_KEY = groupKey(Group.Automated)

private data class ListPrefs(
    val mode: ViewMode = ViewMode.State,
    val query: String = "",
    val collapsed: Set<String> = setOf(AUTOMATED_KEY),
    val refreshing: Boolean = false,
)

/** What the user changes, applied at once even while the list is frozen: grouping, search, folds, profile. */
private data class ListKey(val mode: ViewMode, val query: String, val collapsed: Set<String>, val filter: ProfileFilter)

class SessionsViewModel(
    private val repo: SessionsRepository,
    private val profileFilter: ProfileFilterStore,
    private val updateNotice: UpdateNoticeStore,
    outbox: Outbox? = null,
    assistants: StateFlow<List<Assistant>> = MutableStateFlow(emptyList()),
    private val answers: ListAnswers? = null,
    lists: StateFlow<ListsState> = MutableStateFlow(ListsState()),
    settingUp: StateFlow<List<SettingUp>> = MutableStateFlow(emptyList()),
    setUps: StateFlow<SetUpsState> = MutableStateFlow(SetUpsState()),
    private val settings: SettingsRepository? = null,
    private val needs: dev.pooltime.core.needs.NeedAnswers? = null,
) : ViewModel() {
    /** What is known of assistants. */
    private data class Known(val every: List<Assistant>, val lists: ListsState, val up: List<SettingUp>, val set: SetUpsState, val offers: Boolean)

    private val known = combine(assistants, lists, settingUp, setUps, settings?.settings ?: MutableStateFlow(AppSettings())) { a, l, u, s, p -> Known(a, l, u, s, p.offersAssistant) }

    /** The list no longer offers to set one up; the settings bring it back. */
    fun hideOffer() {
        settings?.setOffersAssistant(false)
        _messages.tryEmit("Hidden. Settings can show it again.")
    }

    /** What each session's row says of messages sent to it that this device still keeps. */
    val kept: StateFlow<Map<String, KeptNote>> = (outbox?.messages ?: MutableStateFlow(emptyList()))
        .map(::keptNotes).stateIn(viewModelScope, SharingStarted.Eagerly, emptyMap())

    /** An answer to an assistant that can still be taken back. */
    val held: StateFlow<Given?> = (answers?.state?.map { it.holding } ?: MutableStateFlow(null)).stateIn(viewModelScope, SharingStarted.Eagerly, null)

    /** The same for an answer to a session that an assistant looks after. */
    val heldNeed: StateFlow<dev.pooltime.core.needs.NeedAnswer?> = (needs?.state?.map { all -> all.firstOrNull { it.step == dev.pooltime.core.lists.GivenStep.Holding } } ?: MutableStateFlow(null))
        .stateIn(viewModelScope, SharingStarted.Eagerly, null)

    fun undoAnswer() {
        // One can be taken back at a time.
        if (needs?.undo() == null) answers?.undo()
    }

    private val prefs = MutableStateFlow(ListPrefs())
    private val _messages = MutableSharedFlow<String>(extraBufferCapacity = 4)

    /** One-off messages for a snackbar (command results and failures). */
    val messages: SharedFlow<String> = _messages

    /** True while a finger is on the list, it scrolls, or did so in the last [THAW_MS] (D50). */
    private val holding = MutableStateFlow(false)
    private var thaw: Job? = null
    private var shown: List<Section> = emptyList()
    private var shownFor: ListKey? = null

    val ui: StateFlow<SessionsUi> = combine(combine(repo.state, known, ::Pair), prefs, holding, profileFilter.filter, updateNotice.dismissed) { (s, known), p, hold, chosen, dismissed ->
        val every = known.every
        val all = s.snapshot
        val profiles = all?.let(::profileCounts).orEmpty()
        val filter = effectiveFilter(chosen, profiles)
        val snap = all?.let { it.copy(sessions = it.sessions.filter(filter::matches), offlineSessions = it.offlineSessions.filter(filter::matches)) }
        val mine = every.filter { filter.matches(it.list.profile) }
        val up = known.up.filter { filter.matches(it.list.profile) }
        val search = Filter.parse(p.query)
        val fresh = snap?.let { sections(it, search, p.mode, hidden = mine.mapTo(HashSet()) { a -> a.id }.apply { up.mapTo(this) { u -> u.id } }) }.orEmpty()
        // Rows never move under the finger: frozen, the shown layout stays and only row data updates.
        // A change the user made (grouping, search, profile) always applies at once.
        val key = ListKey(p.mode, p.query, p.collapsed, filter)
        val secs = freeze(shown, fresh, frozen = hold && key == shownFor)
        shown = secs
        shownFor = key
        // A search looks inside the Automated group, folded or not.
        val folds = if (Filter.parse(p.query).isEmpty) p.collapsed else p.collapsed - AUTOMATED_KEY
        fun finds(title: String, session: FleetSession?) = search.isEmpty || session?.let { search.matches(it) } == true || (search.state == null && title.lowercase().contains(search.name ?: search.text))
        SessionsUi(
            settingUp = up.filter { finds(it.list.title, it.session) },
            begun = known.set.begun.values.filter { b -> search.isEmpty && filter.matches(b.profile) && up.none { it.list.project == b.project } },
            offer = setUpOffer(all, known.lists.lists, filter).takeIf { known.offers && search.isEmpty && known.lists.loaded },
            assistants = mine.filter { finds(it.list.title, it.session) },
            sections = secs,
            counts = snap?.let { counts(it, mine) } ?: Counts(),
            allCounts = all?.let { counts(it, every) } ?: Counts(),
            link = s.link,
            loaded = snap != null,
            mode = p.mode,
            query = p.query,
            collapsed = folds,
            refreshing = p.refreshing,
            machinesOnline = snap?.machines?.count { it.online } ?: 0,
            machinesTotal = snap?.machines?.size ?: 0,
            machines = snap?.machines.orEmpty(),
            allSessions = all?.sessions.orEmpty(),
            cached = s.cached,
            updatedAt = s.updatedAt,
            profiles = profiles,
            filter = filter,
            showSwitcher = showsSwitcher(profiles),
            tagRows = filter == ProfileFilter.All && showsSwitcher(profiles),
            offline = offlineMarks(snap),
            modelPills = snap?.let { sn -> secs.flatMap { it.sessions }.mapNotNull { s -> modelPill(s, sn)?.let { s.sessionId to it } }.toMap() }.orEmpty(),
            canAutomate = ServerCapability.AUTOMATED in all?.serverCapabilities.orEmpty(),
            updateProblem = all?.updateProblem?.takeIf { UpdateNoticeStore.id(it) != dismissed },
        )
    }.stateIn(viewModelScope, SharingStarted.Eagerly, SessionsUi())

    /** The Sessions tab's badge: sessions waiting for you in every profile, whatever the filter. */
    val needYouBadge: StateFlow<Int> = combine(repo.state, assistants) { st, a -> st.snapshot?.let { counts(it, a) }?.blocked ?: 0 }
        .stateIn(viewModelScope, SharingStarted.Eagerly, 0)

    /** Show [f]'s sessions; remembered for this fleet. */
    fun setFilter(f: ProfileFilter) = profileFilter.set(f)

    /**
     * The chip's tap: flip to the filter shown before this one (or the next profile when there is
     * none yet). Returns the filter now shown; nothing changes when there is nothing to switch.
     */
    fun quickSwitch(): ProfileFilter = switchTo { current, profiles -> quickSwitchFilter(current, profileFilter.previous(), profiles) }

    /** A swipe on the header: the next ([step] 1) or previous (-1) along All → each profile → All. */
    fun cycleProfile(step: Int): ProfileFilter = switchTo { current, profiles -> cycleFilter(current, profiles, step) }

    /** From the store's filter (not [ui]'s, which may trail a quick second tap). */
    private fun switchTo(pick: (ProfileFilter, List<ProfileCount>) -> ProfileFilter): ProfileFilter {
        val profiles = ui.value.profiles
        val current = effectiveFilter(profileFilter.current(), profiles)
        if (!showsSwitcher(profiles)) return current
        return pick(current, profiles).also(profileFilter::set)
    }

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

    fun dismissUpdate(p: UpdateProblem) = updateNotice.dismiss(p)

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

    /** Nothing goes to a session whose machine is offline: say so instead of the server's error. */
    private fun refused(s: FleetSession): Boolean {
        val m = offlineMark(repo.state.value.snapshot, s) ?: return false
        _messages.tryEmit(offlineMessage(m, nowMs()))
        return true
    }

    fun togglePin(s: FleetSession) {
        if (!refused(s)) act(if (s.pinned) "Unpinned ${s.name}" else "Pinned ${s.name}") { repo.pin(s.sessionId, !s.pinned) }
    }

    fun toggleAutomated(s: FleetSession) {
        val on = s.automated == null
        if (!refused(s)) act(if (on) "Marked ${s.name} automated" else "${s.name} is yours again") { repo.setAutomated(s.sessionId, on) }
    }

    /** The flag dismissed in the list, while it can be taken back. */
    val dismissed: StateFlow<Dismissals.Held?> = repo.dismissals.heldBy(this).stateIn(viewModelScope, SharingStarted.Eagerly, null)

    /** Why a dismissal was refused (the flag is back). */
    val refusedDismissals: Flow<String> = repo.dismissals.refused

    fun dismissFlag(s: FleetSession) = repo.dismissals.dismiss(s, by = this)

    fun undoDismiss() = repo.dismissals.undo(by = this)

    /** The list is left: what was dismissed in it goes now. */
    fun sendDismissed() = repo.dismissals.sendNow(by = this)

    fun stop(s: FleetSession) {
        if (!refused(s)) act("Stopped ${s.name}") { repo.stopSession(s.sessionId) }
    }

    /** The row goes at once (the repository applies it); it comes back if the server refuses. */
    fun remove(s: FleetSession) {
        if (!refused(s)) act("Removed ${s.name}") { repo.removeSession(s.sessionId) }
    }

    companion object {
        const val THAW_MS = 1_500L
    }
}
