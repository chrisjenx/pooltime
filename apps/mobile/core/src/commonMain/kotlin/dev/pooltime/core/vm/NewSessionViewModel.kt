package dev.pooltime.core.vm

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.PastedImage
import dev.pooltime.core.proto.Placement
import dev.pooltime.core.proto.effectiveLocation
import dev.pooltime.core.repo.ProfileFilterStore
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.sessions.ProfileOption
import dev.pooltime.core.sessions.dispatchTarget
import dev.pooltime.core.sessions.profileOptions
import dev.pooltime.core.drafts.Draft
import dev.pooltime.core.drafts.DraftImage
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.drafts.insertOnOwnLine
import dev.pooltime.core.drafts.removeOwnLine
import dev.pooltime.core.sessions.NO_PROJECT
import dev.pooltime.core.sessions.NewSessionRequest
import dev.pooltime.core.sessions.canStartWithoutProject
import dev.pooltime.core.sessions.defaultLocation
import dev.pooltime.core.sessions.noProjectError
import dev.pooltime.core.sessions.RepoChoice
import dev.pooltime.core.sessions.Targets
import dev.pooltime.core.sessions.locationChoices
import dev.pooltime.core.sessions.locationTarget
import dev.pooltime.core.sessions.repoChoices
import dev.pooltime.core.model.newSessionModelSupported
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.filter
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/** A session the server started: where, and why there (null [placement] from older servers). */
data class Started(val machine: String, val sessionId: String?, val placement: Placement?) {
    /** `Placed on mini-a: least loaded · busy 6/12 · …`, or `Started on mini-a`. */
    val headline: String
        get() = placement?.summary?.takeIf { it.isNotBlank() }?.let { "Placed on $it" } ?: "Started on $machine"

    /** Set when it went somewhere over capacity or short of memory. */
    val warning: String? get() = placement?.warning?.takeIf { it.isNotBlank() }
}

data class MachineChoice(val name: String, val online: Boolean, val canDispatch: Boolean)

data class NewSessionUi(
    val prompt: String = "",
    /**
     * A repo picked in the list (`project` or name), or [NO_PROJECT] for a new folder of the
     * session's own; `@repo` in the prompt wins over it.
     */
    val repo: String? = null,
    val subdir: String = "",
    /** A machine's name, `@remote` / `@local` for any machine there, or null to let the server place it. */
    val machine: String? = null,
    val name: String = "",
    val images: List<PastedImage> = emptyList(),
    val repos: List<RepoChoice> = emptyList(),
    /** Whether to offer "No project": an online machine matching [machine] can start one. */
    val noProject: Boolean = false,
    val machines: List<MachineChoice> = emptyList(),
    /** `@remote` / `@local`, offered while the online machines are at both locations. */
    val locations: List<String> = emptyList(),
    /** `@remote` / `@local`: where a session with no [machine] starts; null for any machine. */
    val defaultPlace: String? = null,
    /** No machine at [defaultPlace] is online, so it starts on another. */
    val defaultOffline: Boolean = false,
    /** A profile picked in the form; null follows the list's filter. */
    val pickedProfile: String? = null,
    /** The profiles the session can start in; the picker shows when there are two or more. */
    val profiles: List<ProfileOption> = emptyList(),
    /** The profile it will start in (the pick, else the filter's, else the machine's default). */
    val profile: String? = null,
    /** The model picked (`sonnet`), or null for the profile's default. Not remembered between starts. */
    val model: String? = null,
    /** The effort picked (`low`), or null for the profile's default. */
    val effort: String? = null,
    /** The server and a machine it may start on take a model and effort: the pickers show. */
    val canPickModel: Boolean = false,
    val sending: Boolean = false,
    val error: String? = null,
) {
    val canSend: Boolean get() = prompt.isNotBlank() && !sending

    /** "No project" is picked: no repo, no folder in it. */
    val folder: Boolean get() = repo == NO_PROJECT
}

class NewSessionViewModel(
    private val repo: SessionsRepository,
    private val drafts: DraftStore,
    private val profileFilter: ProfileFilterStore,
) : ViewModel() {
    private val local = MutableStateFlow(
        drafts.load(DraftKeys.NEW_SESSION).let { d -> NewSessionUi(prompt = d.text, images = d.images.map { PastedImage(it.id, it.type, it.data) }) },
    )

    private fun saveDraft() {
        val l = local.value
        drafts.update(DraftKeys.NEW_SESSION, Draft(l.prompt, l.tagged().map { DraftImage(it.id, it.ext, it.data) }))
    }

    /** The images whose tag is still in the prompt: the others were deleted with it. */
    private fun NewSessionUi.tagged() = images.filter { "[Image #${it.id}]" in prompt }

    init {
        // Something was shared into the form while it is open.
        viewModelScope.launch {
            drafts.replaced.filter { it == DraftKeys.NEW_SESSION }.collect {
                val d = drafts.load(it)
                local.update { l -> l.copy(prompt = d.text, images = d.images.map { i -> PastedImage(i.id, i.type, i.data) }, error = null) }
            }
        }
    }

    override fun onCleared() {
        drafts.flush()
    }
    private val _started = MutableSharedFlow<Started>(extraBufferCapacity = 1)

    /** The started session: its machine and why there, once the server placed it. */
    val started: SharedFlow<Started> = _started

    val ui: StateFlow<NewSessionUi> = combine(repo.state, local, profileFilter.filter) { s, l, filter ->
        val snap = s.snapshot
        val options = snap?.let { profileOptions(it, l.machine) }.orEmpty()
        val target = snap?.let { dispatchTarget(it, l.machine, filter, l.pickedProfile) }
        l.copy(
            repos = snap?.let { repoChoices(it, l.machine) }.orEmpty(),
            noProject = snap?.let { canStartWithoutProject(it, l.machine) } ?: false,
            machines = snap?.machines?.map { MachineChoice(it.name, it.online, Capability.DISPATCH in it.capabilities) }.orEmpty(),
            locations = snap?.let(::locationChoices)?.map(::locationTarget).orEmpty(),
            defaultPlace = snap?.let(::defaultLocation)?.let(::locationTarget),
            defaultOffline = snap != null && defaultLocation(snap)?.let { l -> snap.machines.none { it.online && it.effectiveLocation == l } } == true,
            profiles = options,
            // Nothing named: the agent starts it in its default.
            profile = target?.profile ?: options.firstOrNull { it.default }?.id ?: options.firstOrNull()?.id,
            canPickModel = newSessionModelSupported(snap, l.machine),
        )
    }.stateIn(viewModelScope, SharingStarted.Eagerly, NewSessionUi())

    fun setPrompt(t: String) {
        local.update { it.copy(prompt = t, error = null) }
        saveDraft()
    }
    /** A repo's target, or [NO_PROJECT]. */
    fun setRepo(r: String?) = local.update { it.copy(repo = r, error = null) }
    fun setSubdir(t: String) = local.update { it.copy(subdir = t) }
    fun setMachine(m: String?) = local.update { it.copy(machine = m, error = null) }
    fun setName(t: String) = local.update { it.copy(name = t) }
    fun setProfile(id: String?) = local.update { it.copy(pickedProfile = id, error = null) }

    /** A model alias to start on, or null for the profile's default. */
    fun setModel(model: String?) = local.update { it.copy(model = model, error = null) }

    /** An effort level to start with, or null for the profile's default. */
    fun setEffort(effort: String?) = local.update { it.copy(effort = effort, error = null) }

    fun addImage(ext: String, base64: String) {
        local.update {
            val id = (it.images.maxOfOrNull { i -> i.id } ?: 0) + 1
            it.copy(images = it.images + PastedImage(id, ext, base64), prompt = insertOnOwnLine(it.prompt, -1, -1, "[Image #$id]").text)
        }
        saveDraft()
    }

    fun removeImage(id: Int) {
        local.update { it.copy(images = it.images.filterNot { i -> i.id == id }, prompt = removeOwnLine(it.prompt, "[Image #$id]", it.prompt.length).text) }
        saveDraft()
    }

    /** What would be sent: mentions in the prompt override the pickers. */
    fun resolve(): Result<Resolved> {
        val l = local.value
        val snap = repo.state.value.snapshot ?: return Result.failure(IllegalStateException("not connected yet"))
        val req = NewSessionRequest.parse(l.prompt, Targets.of(snap))
        val machine = req.machine ?: l.machine
        // `@home` in the prompt, else "No project" picked unless the prompt names a repo.
        val folder = req.folder || (req.repo == null && l.folder)
        if (folder) noProjectError(snap, machine)?.let { return Result.failure(IllegalStateException(it)) }
        val repoName = when {
            folder -> ""
            else -> req.repo ?: l.repo ?: repoChoices(snap, machine).singleOrNull()?.target
                ?: return Result.failure(IllegalStateException("pick a repo"))
        }
        val subdir = if (folder) null else req.subdir ?: l.subdir.trim().trim('/').ifEmpty { null }
        if (req.prompt.isBlank()) return Result.failure(IllegalStateException("write a prompt"))
        val name = l.name.trim().ifEmpty { req.name() }
        val target = dispatchTarget(snap, machine, profileFilter.current(), l.pickedProfile)
        // A pick only where it can be taken (the pickers hide otherwise; `@machine` in the prompt may name an older one).
        val picked = l.model != null || l.effort != null
        if (picked && !newSessionModelSupported(snap, target.machine)) {
            return Result.failure(IllegalStateException("${target.machine ?: "no online machine"} can't start on a chosen model or effort (update its pooltime)"))
        }
        return Result.success(Resolved(repoName, subdir, target.machine, name, req.prompt, target.profile, folder, l.model, l.effort))
    }

    data class Resolved(
        val repo: String,
        val subdir: String?,
        val machine: String?,
        val name: String,
        val prompt: String,
        /** Named only where the server and the machine's agent both take a profile. */
        val profile: String? = null,
        /** No project: [repo] is empty and [subdir] null. */
        val folder: Boolean = false,
        /** The model and effort to start on; null for the profile's. */
        val model: String? = null,
        val effort: String? = null,
    )

    fun start() {
        if (!local.value.canSend) return
        val r = resolve().getOrElse { e ->
            local.update { it.copy(error = e.message) }
            return
        }
        val sent = local.value.prompt.trimEnd()
        local.update { it.copy(sending = true, error = null) }
        viewModelScope.launch {
            try {
                val out = repo.dispatch(r.repo, r.name, r.prompt, r.machine, r.subdir, local.value.tagged(), r.profile, r.folder, r.model, r.effort)
                // What was shared into the form meanwhile is for the next one.
                val now = local.value
                val rest = if (now.prompt.startsWith(sent)) now.prompt.removePrefix(sent).trim() else ""
                local.value = NewSessionUi(prompt = rest, images = now.images.filter { "[Image #${it.id}]" in rest })
                if (rest.isEmpty()) drafts.clear(DraftKeys.NEW_SESSION) else saveDraft()
                _started.tryEmit(Started(out.machine, out.result.sessionId, out.placement))
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                local.update { it.copy(sending = false, error = e.message ?: "could not start the session") }
            }
        }
    }
}
