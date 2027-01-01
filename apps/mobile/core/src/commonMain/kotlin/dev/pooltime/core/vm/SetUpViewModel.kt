package dev.pooltime.core.vm

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.pooltime.core.lists.Assistants
import dev.pooltime.core.lists.Begun
import dev.pooltime.core.lists.Checked
import dev.pooltime.core.lists.Lists
import dev.pooltime.core.lists.NotStarted
import dev.pooltime.core.lists.OwnerList
import dev.pooltime.core.lists.Running
import dev.pooltime.core.lists.SetUps
import dev.pooltime.core.lists.SettingUp
import dev.pooltime.core.lists.isProject
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.ProfileFilterStore
import dev.pooltime.core.repo.SessionsState
import dev.pooltime.core.sessions.ProfileCount
import dev.pooltime.core.sessions.ProfileFilter
import dev.pooltime.core.sessions.effectiveFilter
import dev.pooltime.core.sessions.profileCounts
import dev.pooltime.core.sessions.rowAge
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/** A repository that an assistant can be for. [at]: when its owner last worked there (Unix ms). */
data class RepoRow(val project: String, val at: Long?, /** The list of the assistant that it has. */ val has: OwnerList?)

/** What the session list offers: an assistant for [project], or [another] one. */
data class SetUpOffer(val project: String?, val another: Boolean)

/** The list of [project]'s assistant in the profiles that [filter] shows, but for one that was turned off. */
fun assistantOf(project: String, lists: List<OwnerList>, filter: ProfileFilter): OwnerList? =
    lists.firstOrNull { it.project.equals(project, ignoreCase = true) && it.running != Running.Off && filter.matches(it.profile) }

/** The repositories they worked in, the latest first, then the others that a machine has; those with an assistant last. */
fun setUpRepos(snap: Snapshot, lists: List<OwnerList>, filter: ProfileFilter): List<RepoRow> {
    val at = LinkedHashMap<String, Long?>()
    for (s in snap.sessions + snap.offlineSessions) {
        val p = s.project.lowercase().takeIf { isProject(it) && filter.matches(s) } ?: continue
        // A session that runs by itself isn't where they worked.
        val t = rowAge(s).takeIf { s.automated == null }
        at[p] = listOfNotNull(at[p], t).maxOrNull()
    }
    for (r in snap.machines.flatMap { it.repos }) r.project?.lowercase()?.takeIf(::isProject)?.let { if (it !in at) at[it] = null }
    return at.map { (p, t) -> RepoRow(p, t, assistantOf(p, lists, filter)) }
        .sortedWith(compareBy<RepoRow> { it.has != null }.thenByDescending { it.at ?: Long.MIN_VALUE }.thenBy { it.project })
}

/** Null where the server sets none up. */
fun setUpOffer(snap: Snapshot?, lists: List<OwnerList>, filter: ProfileFilter): SetUpOffer? {
    if (snap == null || ServerCapability.ASSISTANT_CHECK !in snap.serverCapabilities) return null
    return SetUpOffer(
        setUpRepos(snap, lists, filter).firstOrNull { it.has == null }?.project,
        another = lists.any { it.running != Running.Off && filter.matches(it.profile) },
    )
}

data class SetUpUi(
    /** `owner/repo`; null until one is chosen. */
    val project: String? = null,
    val repos: List<RepoRow> = emptyList(),
    val profiles: List<ProfileCount> = emptyList(),
    val checked: Checked? = null,
    /** It is being looked up. */
    val looking: Boolean = false,
    /** Why it isn't known. */
    val trouble: String? = null,
    /** They chose one that can't. */
    val note: String? = null,
    /** The start that is on its way. */
    val begun: Begun? = null,
    /** Why the last one didn't start. */
    val failed: NotStarted? = null,
    /** It is being set up already: its page stands in the place of all this. */
    val its: SettingUp? = null,
    /** It has an assistant that works: its session. */
    val works: String? = null,
)

/** The start screen for an assistant of a repository: where it would run, and what is missing. */
class SetUpViewModel(
    first: String?,
    profile: String?,
    private val fleet: StateFlow<SessionsState>,
    private val lists: Lists,
    private val setUps: SetUps,
    private val assistants: Assistants,
    private val profiles: ProfileFilterStore,
) : ViewModel() {
    private data class Picked(
        val project: String?, val profile: String? = null, val machine: String? = null,
        val checked: Checked? = null, val looking: Boolean = false, val trouble: String? = null, val note: String? = null,
    )

    private val picked = MutableStateFlow(Picked(first?.lowercase()?.takeIf(::isProject), profile))
    private var look: Job? = null

    private fun filter(snap: Snapshot?): ProfileFilter = effectiveFilter(profiles.current(), snap?.let(::profileCounts).orEmpty())

    val ui: StateFlow<SetUpUi> = combine(fleet, lists.state, setUps.state, picked, assistants.settingUp) { f, l, s, p, up ->
        val filter = p.profile?.let(ProfileFilter::Only) ?: filter(f.snapshot)
        val has = p.project?.let { assistantOf(it, l.lists, filter) }
        SetUpUi(
            project = p.project,
            repos = f.snapshot?.let { setUpRepos(it, l.lists, filter) }.orEmpty(),
            profiles = f.snapshot?.let(::profileCounts).orEmpty(),
            checked = p.checked, looking = p.looking, trouble = p.trouble, note = p.note,
            begun = s.begun[p.project], failed = s.failed[p.project],
            its = has?.let { h -> up.firstOrNull { it.list.id == h.id } },
            works = has?.takeIf { it.running == Running.On || it.running == Running.Paused }?.assistant,
        )
    }.stateIn(viewModelScope, SharingStarted.Eagerly, SetUpUi(project = picked.value.project))

    init {
        // Once the connection is there (again), and after a start that failed: what is missing may be something else.
        viewModelScope.launch { fleet.map { it.link == Link.Live }.distinctUntilChanged().collect { if (it) check() } }
        viewModelScope.launch { ui.map { it.failed }.distinctUntilChanged().collect { if (it != null) check() } }
    }

    /** They look at it. */
    private val open = MutableStateFlow(false)

    fun shown() {
        open.value = true
        lists.watch(list = true)
    }

    fun left() {
        open.value = false
        lists.unwatch(list = true)
    }

    fun pickProject(project: String) = pick { Picked(project, profile = it.profile) }

    fun pickProfile(id: String) = pick { it.copy(profile = id, machine = null, checked = null) }

    fun pickMachine(name: String) = pick { it.copy(machine = name, checked = null) }

    private fun pick(f: (Picked) -> Picked) {
        picked.update { f(it).copy(trouble = null, note = null) }
        check()
    }

    /** Look again, so that they see that it does. */
    fun lookAgain() {
        picked.update { it.copy(checked = null, trouble = null, note = null) }
        check()
    }

    private fun check() {
        look?.cancel()
        val p = picked.value
        val project = p.project ?: return
        look = viewModelScope.launch {
            while (true) {
                if (setUps.state.value.begun[project] == null && assistantOf(project, lists.state.value.lists, filter(fleet.value.snapshot)) == null) {
                    picked.update { it.copy(looking = true) }
                    try {
                        val wanted = p.profile ?: (filter(fleet.value.snapshot) as? ProfileFilter.Only)?.id
                        val c = setUps.check(project, wanted, p.machine)
                        // The one that they chose can't: any other will do, and they are told.
                        val other = p.machine?.takeIf { c.machine != null && it != c.machine }
                        picked.update { it.copy(checked = c, looking = false, trouble = null, machine = it.machine.takeIf { other == null }, note = other?.let { m -> "$m can't run it now" } ?: it.note) }
                    } catch (e: CancellationException) {
                        throw e
                    } catch (e: Exception) {
                        // What was known before may not be so any more.
                        picked.update { it.copy(checked = null, looking = false, trouble = e.message ?: "The fleet server doesn't answer.") }
                        return@launch
                    }
                }
                // A machine may come while they look on.
                if (picked.value.checked?.machine != null) return@launch
                delay(AGAIN_MS)
                combine(open, fleet) { on, f -> on && f.link == Link.Live }.first { it }
            }
        }
    }

    /** Start it as the screen said. [seen]: what they had on it. */
    fun begin(seen: Checked, keep: Boolean? = null): Boolean {
        val p = picked.value
        return p.checked == seen && setUps.begin(p.project ?: return false, seen, keep)
    }

    companion object {
        const val AGAIN_MS = 5_000L
    }
}
