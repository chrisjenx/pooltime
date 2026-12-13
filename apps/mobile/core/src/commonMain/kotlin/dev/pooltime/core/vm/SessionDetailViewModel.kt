package dev.pooltime.core.vm

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.PastedImage
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.repo.TranscriptRepository
import dev.pooltime.core.drafts.Draft
import dev.pooltime.core.drafts.DraftImage
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.util.debugLog
import dev.pooltime.core.transcript.Item
import dev.pooltime.core.transcript.Suggestion
import dev.pooltime.core.transcript.ToolCall
import dev.pooltime.core.transcript.Trigger
import dev.pooltime.core.transcript.apply
import dev.pooltime.core.transcript.buildItems
import dev.pooltime.core.transcript.Row
import dev.pooltime.core.transcript.groupTools
import dev.pooltime.core.transcript.mentionSuggestions
import dev.pooltime.core.transcript.openPlan
import dev.pooltime.core.transcript.openQuestion
import dev.pooltime.core.transcript.closingChoices
import dev.pooltime.core.sessions.needsInput
import dev.pooltime.core.sessions.stateGroup
import dev.pooltime.core.sessions.Group
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.transcript.slashSuggestions
import dev.pooltime.core.transcript.triggerAt
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.conflate
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.flowOn
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class SessionDetailUi(
    val session: FleetSession? = null,
    val machine: MachineInfo? = null,
    /** The session left the fleet (removed, or its machine went offline). */
    val gone: Boolean = false,
    val link: Link = Link.Idle,
    val reply: String = "",
    /**
     * Bumped when [reply] changes other than by typing (a choice chip, an image tag, a send): the
     * screen then takes [reply] into its field. Typing never round-trips through here, as a stale
     * value arriving a frame late would undo the newest keystrokes.
     */
    val replyEdit: Int = 0,
    val images: List<PastedImage> = emptyList(),
    val busy: Boolean = false,
    /** Completions for the `/` or `@` word at the cursor. */
    val suggestions: List<Suggestion> = emptyList(),
)

/** The transcript as rows, rebuilt off the main thread and conflated while batches stream in. */
data class TranscriptUi(
    val items: List<Item> = emptyList(),
    /** [items] with back-to-back tool calls collapsed into groups (D54): what the list shows. */
    val rows: List<Row> = emptyList(),
    val subagents: Map<String, List<Item>> = emptyMap(),
    val loaded: Boolean = false,
    val canLoadOlder: Boolean = false,
    val loadingOlder: Boolean = false,
    val link: Link = Link.Idle,
    /** Old agent: no transcript, show the peek. */
    val unsupported: Boolean = false,
    /** An `AskUserQuestion` waiting for an answer. */
    val question: ToolCall? = null,
    /** An `ExitPlanMode` waiting for approval. */
    val plan: ToolCall? = null,
    /** Options Claude listed in its last message and asked to pick from, as tappable chips. */
    val choices: List<String> = emptyList(),
    val receivedAt: Long = 0,
)

class SessionDetailViewModel(
    private val sessionId: String,
    private val repo: SessionsRepository,
    private val connection: ConnectionRepository,
    private val drafts: DraftStore,
) : ViewModel() {
    private val draftKey = DraftKeys.session(sessionId)
    private val transcriptRepo = TranscriptRepository(connection, sessionId, viewModelScope, log = ::debugLog)

    /** Questions and plans answered from here: hidden at once, whatever the transcript says next. */
    private val answered = MutableStateFlow<Set<String>>(emptySet())

    val transcript: StateFlow<TranscriptUi> = combine(transcriptRepo.state, answered, repo.state) { t, done, sessions ->
        Triple(t, done, sessions.snapshot?.sessions?.firstOrNull { it.sessionId == sessionId })
    }
        .map { (t, done, session) ->
            val items = buildItems(t.entries)
            // A pending question holds Claude Code's turn, but its job file often still says
            // "working" (not "blocked"), so a running session counts too; a finished one does not.
            val live = session?.let { needsInput(it) || it.state == SessionState.Working || it.state == SessionState.Unknown } ?: true
            // Choices in plain text: only once the turn ended (the session waits, idles or is done).
            val idle = session?.let { stateGroup(it) != Group.Working } ?: false
            val question = openQuestion(items)?.takeIf { live && it.id !in done }
            val plan = openPlan(items)?.takeIf { live && it.id !in done }
            TranscriptUi(
                items = items,
                rows = groupTools(items),
                subagents = t.subagents.mapValues { (_, e) -> buildItems(e) },
                loaded = t.loaded,
                canLoadOlder = t.before != null,
                loadingOlder = t.loadingOlder,
                link = t.link,
                unsupported = t.unsupported,
                // Hidden once answered from here: an answer may not show up in the transcript.
                question = question,
                plan = plan,
                choices = if (idle && question == null && plan == null) closingChoices(items).orEmpty() else emptyList(),
                receivedAt = t.receivedAt,
            )
        }
        .distinctUntilChanged()
        .flowOn(Dispatchers.Default)
        .conflate()
        .stateIn(viewModelScope, SharingStarted.Eagerly, TranscriptUi())

    /** Follow the live transcript while the screen is visible. */
    fun startTranscript() = transcriptRepo.start()
    fun stopTranscript() = transcriptRepo.stop()
    fun loadOlder() { viewModelScope.launch { transcriptRepo.loadOlder() } }
    fun loadSubagent(agentId: String) { viewModelScope.launch { transcriptRepo.loadSubagent(agentId) } }

    // The reply being typed comes back from its draft (D53).
    private val local = MutableStateFlow(
        // replyEdit 1: the draft is an edit the field has not taken yet (the flow starts at 0).
        drafts.load(draftKey).let { d -> SessionDetailUi(reply = d.text, replyEdit = 1, images = d.images.map { PastedImage(it.id, it.type, it.data) }) },
    )

    private fun saveDraft() {
        val l = local.value
        drafts.update(draftKey, Draft(l.reply, l.images.map { DraftImage(it.id, it.ext, it.data) }))
    }

    override fun onCleared() {
        drafts.flush()
    }
    private val _messages = MutableSharedFlow<String>(extraBufferCapacity = 4)
    val messages: SharedFlow<String> = _messages
    private val _closed = MutableSharedFlow<Unit>(extraBufferCapacity = 1)

    /** Emits once the session was removed from here, so the screen can go back. */
    val closed: SharedFlow<Unit> = _closed

    val ui: StateFlow<SessionDetailUi> = combine(repo.state, local) { s, l ->
        val session = s.snapshot?.sessions?.firstOrNull { it.sessionId == sessionId }
        l.copy(
            session = session ?: l.session,
            machine = session?.let { ss -> s.snapshot.machines.firstOrNull { it.name == ss.machine } },
            gone = s.snapshot != null && session == null,
            link = s.link,
        )
    }.stateIn(viewModelScope, SharingStarted.Eagerly, SessionDetailUi())

    fun setReply(text: String) {
        local.update { it.copy(reply = text, replyEdit = it.replyEdit + 1) }
        saveDraft()
    }

    private var trigger: Trigger? = null
    private var lookup: Job? = null

    /** The composer changed: update the text and the `/` / `@` suggestions for the cursor. */
    fun onComposer(text: String, cursor: Int) {
        local.update { it.copy(reply = text) }
        saveDraft()
        val t = triggerAt(text, cursor)
        trigger = t
        lookup?.cancel()
        if (t == null) {
            local.update { it.copy(suggestions = emptyList()) }
            return
        }
        val snap = repo.state.value.snapshot
        val session = ui.value.session
        val machine = snap?.machines?.firstOrNull { it.name == session?.machine }
        if (t.char == '/') {
            local.update { it.copy(suggestions = slashSuggestions(t.query, machine?.resources?.commands.orEmpty())) }
            return
        }
        val machines = snap?.machines?.map { it.name }.orEmpty()
        val repos = snap?.machines?.flatMap { m -> m.repos.map { it.name } }.orEmpty()
        local.update { it.copy(suggestions = mentionSuggestions(t.query, emptyList(), machines, repos)) }
        lookup = viewModelScope.launch {
            delay(150) // a typing burst asks once
            val files = runCatching { connection.api()?.files(sessionId, t.query) }.getOrNull().orEmpty()
            if (trigger == t) local.update { it.copy(suggestions = mentionSuggestions(t.query, files, machines, repos)) }
        }
    }

    /** Put [s] in place of the word being completed; the new text and cursor. */
    fun pick(s: Suggestion): Pair<String, Int>? {
        val t = trigger ?: return null
        val (text, cursor) = apply(local.value.reply, t, s)
        trigger = null
        lookup?.cancel()
        local.update { it.copy(reply = text, suggestions = emptyList()) }
        saveDraft()
        return text to cursor
    }

    /** A chip of an option Claude listed: it goes in the reply (on a line of its own after any text). */
    fun useChoice(choice: String) = setReply(withChoice(local.value.reply, choice))

    /** Answer the open question (or a plan prompt) with [text], as the session's next message. */
    fun answer(text: String) {
        if (text.isBlank()) return
        val t = transcript.value
        val id = t.question?.id ?: t.plan?.id
        // No "sent" note: the answer shows in the conversation. Errors still do.
        act(null, after = { id?.let { i -> answered.update { it + i } } }) { repo.reply(sessionId, text.trim()) }
    }

    /** A file the transcript links to, from the session's machine. */
    suspend fun loadFile(path: String): ByteArray {
        val machine = ui.value.session?.machine ?: error("the session's machine is offline")
        val api = connection.api() ?: error("not joined")
        return api.file(machine, path)
    }

    /** Attach an image; its `[Image #n]` tag goes at the end of the reply. */
    fun addImage(ext: String, base64: String) {
        local.update {
            val id = (it.images.maxOfOrNull { i -> i.id } ?: 0) + 1
            it.copy(images = it.images + PastedImage(id, ext, base64), reply = (it.reply.trimEnd() + " [Image #$id]").trimStart(), replyEdit = it.replyEdit + 1)
        }
        saveDraft()
    }

    fun removeImage(id: Int) {
        local.update { it.copy(images = it.images.filterNot { i -> i.id == id }, reply = it.reply.replace("[Image #$id]", "").trim(), replyEdit = it.replyEdit + 1) }
        saveDraft()
    }

    private fun act(done: String?, after: (() -> Unit)? = null, block: suspend () -> Unit) {
        if (local.value.busy) return
        local.update { it.copy(busy = true) }
        viewModelScope.launch {
            try {
                block()
                done?.let { _messages.tryEmit(it) }
                after?.invoke()
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                _messages.tryEmit(e.message ?: "failed")
            } finally {
                local.update { it.copy(busy = false) }
            }
        }
    }

    fun sendReply() {
        val l = local.value
        if (l.reply.isBlank()) return
        // The draft goes only once the server took the reply; a failed send keeps it. No "sent"
        // note: the reply shows in the conversation at once. Errors still do.
        act(null, after = {
            local.update { it.copy(reply = "", images = emptyList(), replyEdit = it.replyEdit + 1) }
            drafts.clear(draftKey)
        }) {
            repo.reply(sessionId, l.reply.trim(), l.images)
        }
    }

    fun togglePin() {
        val s = ui.value.session ?: return
        act(if (s.pinned) "Unpinned" else "Pinned") { repo.pin(sessionId, !s.pinned) }
    }

    fun rename(name: String) = act("Renamed") { repo.rename(sessionId, name) }
    fun stop() = act("Stopped") { repo.stopSession(sessionId) }
    fun remove() = act("Removed", after = { _closed.tryEmit(Unit) }) { repo.removeSession(sessionId) }
}

/** [reply] with [choice] put in: the choice alone in an empty reply, else on a new line after it. */
fun withChoice(reply: String, choice: String): String =
    if (reply.isBlank()) choice else reply.trimEnd() + "\n" + choice
