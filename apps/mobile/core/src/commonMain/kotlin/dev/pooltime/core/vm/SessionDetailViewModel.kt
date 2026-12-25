package dev.pooltime.core.vm

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.PastedImage
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.Dismissals
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.repo.TranscriptCache
import dev.pooltime.core.repo.TranscriptRepository
import dev.pooltime.core.markdown.MdBlock
import dev.pooltime.core.markdown.parseMarkdown
import dev.pooltime.core.transcript.NoticeKind
import dev.pooltime.core.sessions.atWork
import dev.pooltime.core.sessions.SessionFollower
import dev.pooltime.core.sessions.runningTurn
import dev.pooltime.core.drafts.Draft
import dev.pooltime.core.drafts.DraftImage
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.drafts.AttachmentUi
import dev.pooltime.core.drafts.DraftFile
import dev.pooltime.core.drafts.QuestionDraft
import dev.pooltime.core.drafts.clearQuestionDraft
import dev.pooltime.core.drafts.questionDraft
import dev.pooltime.core.drafts.questionDraftStale
import dev.pooltime.core.drafts.saveQuestionDraft
import dev.pooltime.core.drafts.UPLOAD_INTERRUPTED
import dev.pooltime.core.drafts.attachmentsOf
import dev.pooltime.core.drafts.expandTokens
import dev.pooltime.core.drafts.imageToken
import dev.pooltime.core.drafts.insertInline
import dev.pooltime.core.drafts.nextAttachmentId
import dev.pooltime.core.drafts.removeToken
import dev.pooltime.core.drafts.sendBlockedBy
import dev.pooltime.core.drafts.tokensIn
import dev.pooltime.core.drafts.withUpload
import dev.pooltime.core.drafts.withUploadDone
import dev.pooltime.core.drafts.withUploadFailed
import dev.pooltime.core.withShared
import dev.pooltime.core.util.debugLog
import dev.pooltime.core.util.nowMs
import dev.pooltime.core.transcript.Item
import dev.pooltime.core.transcript.BackgroundItem
import dev.pooltime.core.transcript.backgroundWork
import dev.pooltime.core.transcript.Suggestion
import dev.pooltime.core.transcript.ToolCall
import dev.pooltime.core.transcript.Trigger
import dev.pooltime.core.transcript.apply
import dev.pooltime.core.transcript.buildItems
import dev.pooltime.core.transcript.Row
import dev.pooltime.core.transcript.groupTools
import dev.pooltime.core.transcript.mentionSuggestions
import dev.pooltime.core.transcript.sessionCommands
import dev.pooltime.core.transcript.openPlan
import dev.pooltime.core.transcript.Picks
import dev.pooltime.core.transcript.openQuestion
import dev.pooltime.core.transcript.closingChoices
import dev.pooltime.core.transcript.PendingReply
import dev.pooltime.core.transcript.pendingItems
import dev.pooltime.core.transcript.pendingReply
import dev.pooltime.core.transcript.unseenReplies
import dev.pooltime.core.sessions.needsInput
import dev.pooltime.core.sessions.OfflineMark
import dev.pooltime.core.sessions.offlineMark
import dev.pooltime.core.sessions.offlineMessage
import dev.pooltime.core.net.machineOffline
import dev.pooltime.core.sessions.workGroup
import dev.pooltime.core.sessions.Group
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.transcript.slashSuggestions
import dev.pooltime.core.transcript.triggerAt
import dev.pooltime.core.tunnel.anyPortAllowed
import dev.pooltime.core.tunnel.loopbackSupported
import dev.pooltime.core.tunnel.tunnelsAvailable
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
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
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.sessions.MoveChoice
import dev.pooltime.core.sessions.canMove
import dev.pooltime.core.sessions.moveBlocked
import dev.pooltime.core.sessions.moveChoices
import dev.pooltime.core.proto.RewindMode
import dev.pooltime.core.proto.RewindOutcome
import dev.pooltime.core.rewind.RewindComposer
import dev.pooltime.core.rewind.Rewinds
import dev.pooltime.core.rewind.SessionRewind
import dev.pooltime.core.rewind.promptForComposer
import dev.pooltime.core.upload.SessionUploads
import dev.pooltime.core.upload.UploadComposer
import dev.pooltime.core.upload.UploadSource
import dev.pooltime.core.upload.Uploads
import dev.pooltime.core.upload.canUpload
import dev.pooltime.core.model.ModelControl
import dev.pooltime.core.model.ModelOp
import dev.pooltime.core.model.choiceLabel
import dev.pooltime.core.model.liveOp
import dev.pooltime.core.model.modelChangeMessage
import dev.pooltime.core.model.modelControl
import dev.pooltime.core.model.modelFailedMessage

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
    /** The composer's cursor or selection in [reply] (kept with the draft); -1: the end. */
    val selStart: Int = -1,
    val selEnd: Int = -1,
    val images: List<PastedImage> = emptyList(),
    /** Files uploaded (or uploading) to the session's folder from this reply, each a tag in [reply]. */
    val files: List<DraftFile> = emptyList(),
    /** [images] and [files] as their tags show them, by id. */
    val attachments: List<AttachmentUi> = emptyList(),
    /** Why the reply can't be sent yet (an upload going or failed); null when it can. */
    val sendBlocked: String? = null,
    /** The session's machine and the server both take uploaded files ([canUpload]). */
    val canUpload: Boolean = false,
    val busy: Boolean = false,
    /** Completions for the `/` or `@` word at the cursor. */
    val suggestions: List<Suggestion> = emptyList(),
    /** The server and the session's machine open port tunnels (and this device can show them). */
    val tunnels: Boolean = false,
    /** The machine also opens ports no session owns. */
    val anyPort: Boolean = false,
    /** The fleet server moves sessions: "Move to…" is offered ([canMove]). */
    val canMove: Boolean = false,
    /** Where the session can move to. */
    val moveChoices: List<MoveChoice> = emptyList(),
    /** Why it can't be moved now (shown on the greyed-out action); null when it can. */
    val moveBlocked: String? = null,
    /**
     * Set while the session is listed offline (its machine went away, or is back and has not
     * listed it again yet): nothing can be sent to it. Null once it is live again.
     */
    val offline: OfflineMark? = null,
    /** The composer's model button and its sheet ([modelControl]). */
    val model: ModelControl = ModelControl.Hidden,
)

/** The transcript as rows, rebuilt off the main thread and conflated while batches stream in. */
data class TranscriptUi(
    val items: List<Item> = emptyList(),
    /** [items] with back-to-back tool calls collapsed into groups (D54): what the list shows. */
    val rows: List<Row> = emptyList(),
    val subagents: Map<String, List<Item>> = emptyMap(),
    val loaded: Boolean = false,
    /** Why the conversation isn't shown yet (it failed, or took too long): shown with Retry. */
    val loadError: String? = null,
    val canLoadOlder: Boolean = false,
    val loadingOlder: Boolean = false,
    /** The last older page failed (shown with Retry; no more pages are asked for until then). */
    val olderError: String? = null,
    /** Bumped each time an older page request ends, so the list looks again at whether it needs one. */
    val olderLoads: Int = 0,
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
    /** The session runs a turn now: "working…" shows at the end. */
    val working: Boolean = false,
    /** The session (or work it started) runs: open calls show a spinner; otherwise they are just unfinished. */
    val live: Boolean = false,
    /** Messages parsed as markdown off the main thread, by text, for the rows to use. */
    val markdown: Map<String, List<MdBlock>> = emptyMap(),
    /** Shown from the device's copy while the stream connects. */
    val cached: Boolean = false,
    /** Bumped when the server's history replaced the rows (a rewind's reset): back to the newest. */
    val generation: Int = 0,
    /** Background work the loaded conversation started (shells, subagents, monitors, MCP tasks), newest first. */
    val background: List<BackgroundItem> = emptyList(),
)

class SessionDetailViewModel(
    private val sessionId: String,
    private val repo: SessionsRepository,
    private val connection: ConnectionRepository,
    private val drafts: DraftStore,
    cache: TranscriptCache? = null,
    rewinds: Rewinds? = null,
    /** Where the transcript is built and its markdown parsed: off the main thread. Tests pass
     *  their own dispatcher so `advanceUntilIdle` waits for it. */
    private val compute: CoroutineDispatcher = Dispatchers.Default,
    uploads: Uploads? = null,
) : ViewModel() {
    private val draftKey = DraftKeys.session(sessionId)

    /** The open session across snapshots, followed to a new id if the same job turns up under one. */
    private val follower = SessionFollower(sessionId)

    /** The id commands go to: the session's id now (the agent takes the one it was opened with too). */
    private val currentId: String get() = follower.id

    /** Bumped to look for a missing session again once its grace is over. */
    private val recheck = MutableStateFlow(0)
    private var recheckJob: Job? = null
    private val transcriptRepo = TranscriptRepository(connection, sessionId, viewModelScope, log = ::debugLog, cache = cache)

    /** Markdown parsed so far, by text: each message is parsed once, off the main thread. */
    private val parsed = HashMap<String, List<MdBlock>>()

    private fun markdownOf(items: List<Item>, subagents: Map<String, List<Item>>): Map<String, List<MdBlock>> {
        val out = HashMap<String, List<MdBlock>>()
        fun add(t: String) {
            if (t.isNotBlank()) out[t] = parsed.getOrPut(t) { parseMarkdown(t) }
        }
        for (list in sequenceOf(items) + subagents.values.asSequence()) for (it in list) when (it) {
            is Item.AssistantText -> add(it.text)
            is Item.UserText -> add(it.text)
            is Item.Notice -> if (it.kind == NoticeKind.AgentMessage) add(it.text)
            is Item.Compacted -> it.summary?.let(::add)
            else -> {}
        }
        // Forget texts no longer shown (a rewritten transcript).
        if (parsed.size > out.size * 2 + 64) parsed.keys.retainAll(out.keys)
        return out
    }

    /** Questions and plans answered from here: hidden at once, whatever the transcript says next. */
    private val answered = MutableStateFlow<Set<String>>(emptySet())

    /** Replies sent from here the transcript does not show yet (see [unseenReplies]). */
    private val pending = MutableStateFlow<List<PendingReply>>(emptyList())
    private var pendingIds = 0L

    /** Rows, subagent rows and parsed markdown: rebuilt only when entries change (not on every snapshot). */
    private class Built(
        val items: List<Item>,
        val rows: List<Row>,
        val subagents: Map<String, List<Item>>,
        val markdown: Map<String, List<MdBlock>>,
        val background: List<BackgroundItem>,
    )

    private val built = transcriptRepo.state
        .map { it.entries to it.subagents }
        .distinctUntilChanged { a, b -> a.first === b.first && a.second === b.second }
        .map { (entries, subagents) ->
            val t0 = nowMs()
            val items = buildItems(entries)
            val subs = subagents.mapValues { (_, e) -> buildItems(e) }
            val rows = groupTools(items)
            val t1 = nowMs()
            val md = markdownOf(items, subs)
            if (entries.isNotEmpty()) debugLog("transcript rows: ${items.size} items built in ${t1 - t0} ms, markdown in ${nowMs() - t1} ms (off the main thread)")
            Built(items, rows, subs, md, backgroundWork(items))
        }
        .flowOn(compute)

    val transcript: StateFlow<TranscriptUi> = combine(transcriptRepo.state, built, answered, repo.state, pending) { t, b, done, sessions, sent ->
        // Offline: what it was doing is not known now, so nothing runs and no card or chip is offered.
        val offline = offlineMark(sessions.snapshot, follower.id) != null
        val session = follower.peek(sessions.snapshot?.let(::listed))?.takeUnless { offline }
        val items = b.items
        val working = session?.let(::runningTurn) == true && !t.cached
        // Replies sent from here show at once, after the conversation, until the transcript has them.
        val unseen = unseenReplies(sent, items, nowMs(), working = working || t.cached)
        if (unseen != sent) {
            // Those that arrived go; those left keep which prompts the others took. One sent meanwhile stays as it is.
            val left = unseen.associateBy { it.id }
            val checked = sent.mapTo(HashSet()) { it.id }
            pending.update { cur -> cur.mapNotNull { if (it.id in checked) left[it.id] else it } }
        }
        val waiting = pendingItems(unseen)
        // A pending question holds Claude Code's turn, but its job file often still says
        // "working" (not "blocked"), so a running session counts too; a finished one does not.
        val live = session?.let { needsInput(it) || it.state == SessionState.Working || it.state == SessionState.Unknown } ?: !offline
        // Choices in plain text: only once the turn ended (the session waits, idles or is done). A
        // flag says nothing of the turn.
        val idle = session?.let { workGroup(it) != Group.Working } ?: false
        // A cached copy may be behind: no cards or chips from it until the server answers.
        val question = openQuestion(items)?.takeIf { live && it.id !in done && !t.cached }
        val plan = openPlan(items)?.takeIf { live && it.id !in done && !t.cached }
        run {
            val subs = b.subagents
            val md = b.markdown
            TranscriptUi(
                items = items + waiting,
                rows = b.rows + waiting.map { Row.One(it) },
                background = b.background,
                subagents = subs,
                markdown = md,
                cached = t.cached,
                working = working,
                live = session?.let(::atWork) == true,
                loaded = t.loaded,
                loadError = t.loadError,
                canLoadOlder = t.before != null,
                loadingOlder = t.loadingOlder,
                olderError = t.olderError,
                olderLoads = t.olderLoads,
                link = t.link,
                unsupported = t.unsupported,
                // Hidden once answered from here: an answer may not show up in the transcript.
                question = question,
                plan = plan,
                choices = if (idle && question == null && plan == null && !t.cached) closingChoices(items).orEmpty() else emptyList(),
                receivedAt = t.receivedAt,
                generation = t.generation,
            )
        }
    }
        .distinctUntilChanged()
        .flowOn(compute)
        .conflate()
        .stateIn(viewModelScope, SharingStarted.Eagerly, TranscriptUi())

    /** The screen is visible: the transcript follows then, unless the session's machine is offline. */
    @kotlin.concurrent.Volatile
    private var visible = false

    /** Whether the session was listed offline at the last snapshot looked at. */
    @kotlin.concurrent.Volatile
    private var offlineNow = false

    /** Follow the live transcript while the screen is visible (only the device's copy while offline). */
    fun startTranscript() {
        visible = true
        if (offlineNow) transcriptRepo.showCache() else transcriptRepo.start()
    }

    /** Retry the conversation now (it failed or is taking long); nothing while offline. */
    fun retryTranscript() {
        if (visible && !offlineNow) transcriptRepo.retry()
    }

    fun stopTranscript() {
        visible = false
        transcriptRepo.stop()
    }

    /** The session went offline or came back: stop following, or follow again by itself. */
    private fun onOffline(offline: Boolean) {
        if (offline == offlineNow) return
        offlineNow = offline
        if (!visible) return
        if (offline) {
            transcriptRepo.stop()
            transcriptRepo.showCache()
        } else {
            transcriptRepo.start()
        }
    }
    fun loadOlder() { viewModelScope.launch { transcriptRepo.loadOlder() } }
    fun retryOlder() { viewModelScope.launch { transcriptRepo.retryOlder() } }
    fun loadSubagent(agentId: String) { viewModelScope.launch { transcriptRepo.loadSubagent(agentId) } }

    // The reply being typed comes back from its draft (D53).
    private val local = MutableStateFlow(
        // replyEdit 1: the draft is an edit the field has not taken yet (the flow starts at 0).
        drafts.load(draftKey).let { d ->
            SessionDetailUi(reply = d.text, replyEdit = 1, selStart = d.selStart, selEnd = d.selEnd, images = d.images.map { PastedImage(it.id, it.type, it.data) }, files = d.files)
        },
    )

    private fun saveDraft() {
        val l = local.value
        drafts.update(draftKey, l.toDraft())
    }

    private fun SessionDetailUi.toDraft() = Draft(reply, images.map { DraftImage(it.id, it.ext, it.data) }, selStart, selEnd, files)

    private fun SessionDetailUi.withDraft(d: Draft) =
        copy(reply = d.text, selStart = d.selStart, selEnd = d.selEnd, images = d.images.map { PastedImage(it.id, it.type, it.data) }, files = d.files)

    /** Each attachment's exact tag, by id. */
    private fun SessionDetailUi.tags(): Map<Int, String> = images.associate { it.id to imageToken(it.id) } + files.associate { it.id to it.token }

    /**
     * An attachment whose tag left the text without a Remove (a cut, an undo, a deleted line): kept
     * for [REMOVED_GRACE_MS] (or until a send) so the tag pasted back works again; its upload goes on.
     */
    private class Removed(val image: PastedImage?, var file: DraftFile?, val expiry: Job) {
        fun tag(id: Int): String = image?.let { imageToken(id) } ?: file!!.token
    }

    private val removed = HashMap<Int, Removed>()

    /** The highest attachment number set aside: new attachments are numbered past it. */
    private fun setAside(): Int = removed.keys.maxOrNull() ?: 0

    /**
     * [text] (with its cursor) replaces the reply. Attachments whose tag it no longer has are set
     * aside ([Removed]); ones set aside whose exact tag it has again come back.
     */
    private fun putText(text: String, selStart: Int, selEnd: Int, bump: Boolean) {
        val cur = local.value
        val present = tokensIn(text, cur.tags() + removed.mapValues { (id, r) -> r.tag(id) }).mapTo(HashSet()) { it.id }
        val back = removed.filterKeys { it in present }
        for ((id, r) in back) {
            r.expiry.cancel()
            removed.remove(id)
        }
        for (i in cur.images) if (i.id !in present) removed[i.id] = Removed(i, null, expireLater(i.id))
        for (f in cur.files) if (f.id !in present) removed[f.id] = Removed(null, f, expireLater(f.id))
        local.update {
            it.copy(
                reply = text, selStart = selStart, selEnd = selEnd,
                images = (it.images.filter { i -> i.id in present } + back.values.mapNotNull { r -> r.image }).sortedBy { i -> i.id },
                files = (it.files.filter { f -> f.id in present } + back.values.mapNotNull { r -> r.file }).sortedBy { f -> f.id },
                replyEdit = if (bump) it.replyEdit + 1 else it.replyEdit,
            )
        }
    }

    private fun expireLater(id: Int): Job = viewModelScope.launch {
        delay(REMOVED_GRACE_MS)
        forget(id)
    }

    /** Drop set-aside attachment [id] for good: its upload stops. */
    private fun forget(id: Int) {
        val r = removed.remove(id) ?: return
        r.expiry.cancel()
        if (r.file != null) upload?.cancel(id)
    }

    private fun forgetAll() = removed.keys.toList().forEach(::forget)

    /** Write the draft (and its cursor) now: before the photo picker, which may outlive this process. */
    fun saveNow() {
        saveDraft()
        drafts.flush()
    }

    override fun onCleared() {
        if (rewind.composer === rewound) rewind.composer = null
        if (upload?.composer === uploadComposer) upload.composer = null
        forgetAll()
        drafts.flush()
    }
    private val _messages = MutableSharedFlow<String>(extraBufferCapacity = 4)
    val messages: SharedFlow<String> = _messages
    private val _closed = MutableSharedFlow<Unit>(extraBufferCapacity = 1)

    /** Emits once the session was removed from here, so the screen can go back. */
    val closed: SharedFlow<Unit> = _closed

    private val liveUploads: StateFlow<Map<Int, dev.pooltime.core.upload.UploadUi>> = uploads?.of(sessionId)?.live ?: MutableStateFlow(emptyMap())

    /** This screen's model change: on its way, or refused (see [changeModel]). */
    private val modelOp = MutableStateFlow<ModelOp?>(null)

    val ui: StateFlow<SessionDetailUi> = combine(repo.state, local, recheck, liveUploads, modelOp) { s, l, _, live, op ->
        // Offline rows count as found: the same id goes live again once its machine is back.
        val found = follower.find(s.snapshot?.let(::listed), nowMs())
        found.recheckInMs?.let(::recheckAfter)
        transcriptRepo.retarget(follower.id)
        val offline = found.session?.let { offlineMark(s.snapshot, it) }
        // Missing but not gone yet: still shown as last seen (its new id may come next snapshot).
        val session = found.session ?: follower.last.takeUnless { found.gone }
        val machine = session?.let { ss -> s.snapshot?.machines?.firstOrNull { it.name == ss.machine } }
        val attachments = attachmentsOf(l.images, l.files, live) { upload?.canRetry(it) == true }
        l.copy(
            attachments = attachments,
            sendBlocked = sendBlockedBy(attachments),
            session = session ?: l.session,
            machine = machine,
            gone = found.gone,
            link = s.link,
            canUpload = offline == null && canUpload(machine, s.snapshot),
            tunnels = offline == null && session != null && loopbackSupported && tunnelsAvailable(s.snapshot, session.machine),
            anyPort = offline == null && session != null && loopbackSupported && anyPortAllowed(s.snapshot, session.machine),
            canMove = offline == null && session != null && canMove(s.snapshot),
            moveChoices = if (session != null && s.snapshot != null) moveChoices(s.snapshot, session) else emptyList(),
            moveBlocked = if (session != null && s.snapshot != null) moveBlocked(s.snapshot, session) else null,
            offline = offline,
            model = modelControl(session, machine, s.snapshot, liveOp(op, session?.modelInfo), live = offline == null && !found.gone && found.session != null),
        )
    }.stateIn(viewModelScope, SharingStarted.Eagerly, SessionDetailUi())

    private fun recheckAfter(ms: Long) {
        if (recheckJob?.isActive == true) return
        recheckJob = viewModelScope.launch {
            delay(ms)
            recheck.update { it + 1 }
        }
    }

    fun setReply(text: String) {
        putText(text, text.length, text.length, bump = true)
        saveDraft()
    }

    private var trigger: Trigger? = null
    private var lookup: Job? = null

    /** The composer changed: update the text, its cursor or selection, and the `/` / `@` suggestions for the cursor. */
    fun onComposer(text: String, cursor: Int, selStart: Int = cursor) {
        putText(text, minOf(selStart, cursor), maxOf(selStart, cursor), bump = false)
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
            local.update { it.copy(suggestions = slashSuggestions(t.query, sessionCommands(machine, session))) }
            return
        }
        val machines = snap?.machines?.map { it.name }.orEmpty()
        val repos = snap?.machines?.flatMap { m -> m.repos.map { it.name } }.orEmpty()
        local.update { it.copy(suggestions = mentionSuggestions(t.query, emptyList(), machines, repos)) }
        lookup = viewModelScope.launch {
            delay(150) // a typing burst asks once
            val files = runCatching { connection.api()?.files(currentId, t.query) }.getOrNull().orEmpty()
            if (trigger == t) local.update { it.copy(suggestions = mentionSuggestions(t.query, files, machines, repos)) }
        }
    }

    /** Put [s] in place of the word being completed; the new text and cursor. */
    fun pick(s: Suggestion): Pair<String, Int>? {
        val t = trigger ?: return null
        val (text, cursor) = apply(local.value.reply, t, s)
        trigger = null
        lookup?.cancel()
        putText(text, cursor, cursor, bump = false)
        local.update { it.copy(suggestions = emptyList()) }
        saveDraft()
        return text to cursor
    }

    /** A chip of an option Claude listed: it goes in the reply (on a line of its own after any text). */
    fun useChoice(choice: String) {
        val text = withChoice(local.value.reply, choice)
        local.update { it.copy(reply = text, selStart = text.length, selEnd = text.length, replyEdit = it.replyEdit + 1) }
        saveDraft()
    }

    /** Answer the open question (or a plan prompt) with [text], as the session's next message. */
    fun answer(text: String) {
        if (text.isBlank()) return
        val t = transcript.value
        val id = t.question?.id ?: t.plan?.id
        // No "sent" note: the answer shows in the conversation. Errors still do.
        act(null, after = {
            id?.let { i -> answered.update { it + i } }
            drafts.clearQuestionDraft(sessionId)
        }) { repo.reply(currentId, text.trim()) }
    }

    /**
     * What was picked on question card [callId] (and the tab shown), kept outside the screen so
     * switching sessions or the app being killed does not lose it; null when nothing was.
     */
    fun questionDraft(callId: String): QuestionDraft? = drafts.questionDraft(sessionId)?.takeIf { it.callId == callId }

    /** Keep what is picked on question card [callId] (until it is answered or no longer open). */
    fun saveQuestion(callId: String, picks: Picks, page: Int) = drafts.saveQuestionDraft(sessionId, QuestionDraft(callId, picks, page))

    init {
        // Picks for a question that is no longer open (answered elsewhere, the turn ended, or
        // another question came) go.
        viewModelScope.launch {
            transcript.collect { t ->
                val saved = drafts.questionDraft(sessionId) ?: return@collect
                if (questionDraftStale(saved.callId, t.question?.id, settled = t.loaded && !t.cached)) drafts.clearQuestionDraft(sessionId)
            }
        }
    }

    /** A file the transcript links to, from the session's machine. */
    suspend fun loadFile(path: String): ByteArray {
        val machine = ui.value.session?.machine ?: error("the session's machine is offline")
        val api = connection.api() ?: error("not joined")
        return api.file(machine, path)
    }

    /**
     * Attach an image (sent with the reply): its `[Image #n]` tag goes where the composer's cursor
     * was (in place of a selection), in line with the text, and the cursor goes after it.
     */
    fun addImage(ext: String, base64: String) {
        local.update {
            val id = nextAttachmentId(it.images.map { i -> i.id }, it.files.map { f -> f.id }, setAside())
            val put = insertInline(it.reply, it.selStart, it.selEnd, imageToken(id))
            it.copy(images = it.images + PastedImage(id, ext, base64), reply = put.text, selStart = put.cursor, selEnd = put.cursor, replyEdit = it.replyEdit + 1)
        }
        saveDraft()
    }

    /** Take attachment [id] out of the reply: its tag goes, and its upload stops if it is going. */
    fun removeAttachment(id: Int) {
        val l = local.value
        val cursor = if (l.selEnd < 0) l.reply.length else l.selEnd
        val t = tokensIn(l.reply, l.tags()).firstOrNull { it.id == id }
        if (t == null) {
            local.update { it.copy(images = it.images.filterNot { i -> i.id == id }, files = it.files.filterNot { f -> f.id == id }) }
            upload?.cancel(id)
        } else {
            val out = removeToken(l.reply, t, cursor)
            putText(out.text, out.cursor, out.cursor, bump = true)
        }
        // Removed on purpose: not kept for a paste back.
        forget(id)
        saveDraft()
    }

    /** Send failed upload [id] again (when its file is still at hand). */
    fun retryUpload(id: Int) {
        if (upload?.retry(id) != true) return
        local.update { it.copy(files = it.files.map { f -> if (f.id == id) f.copy(error = null) else f }) }
        saveDraft()
    }

    /** The offline banner's words when the session is listed offline now; null when it is live. */
    private fun offlineNote(): String? = offlineMark(repo.state.value.snapshot, currentId)?.let { offlineMessage(it, nowMs()) }

    private fun act(done: String?, after: (() -> Unit)? = null, failed: (() -> Unit)? = null, block: suspend () -> Unit) {
        if (local.value.busy) return
        // Nothing reaches a session whose machine is offline: say so (the draft stays) instead of sending.
        offlineNote()?.let {
            _messages.tryEmit(it)
            return
        }
        local.update { it.copy(busy = true) }
        viewModelScope.launch {
            try {
                block()
                done?.let { _messages.tryEmit(it) }
                after?.invoke()
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                failed?.invoke()
                // Missing from the fleet (not gone yet, its new id may come): say so, not the
                // server's "unknown session".
                val snap = repo.state.value.snapshot
                val missing = snap != null && follower.peek(listed(snap)) == null
                _messages.tryEmit(
                    when {
                        // It went offline meanwhile: the banner's words, not the server's.
                        e.machineOffline() -> offlineNote() ?: e.message ?: "failed"
                        missing -> GONE_MESSAGE
                        else -> e.message ?: "failed"
                    },
                )
            } finally {
                local.update { it.copy(busy = false) }
            }
        }
    }

    fun sendReply() {
        val l = local.value
        if (l.reply.isBlank() || l.busy) return
        // Uploads are sent as paths: none may be going or failed (the screen disables Send and says why).
        if (sendBlockedBy(attachmentsOf(l.images, l.files, liveUploads.value)) != null) return
        val text = expandTokens(l.reply, l.files).trim()
        // One place at a time: while it is sending the reply stays in the composer; once the
        // server took it, it leaves the composer and shows in the conversation (pending until the
        // transcript has it, queued while Claude works). A failed send keeps the draft. No "sent"
        // note; errors still say so.
        val t = transcript.value
        // An answer to a question or plan becomes its tool result, not a message: nothing to wait for.
        // What the transcript shows now, so only a row arriving after it counts as this reply.
        val awaited = if (t.question == null && t.plan == null) pendingReply(++pendingIds, text, l.images.size, nowMs(), t.items.filterNot { it is Item.UserText && it.pending }) else null
        val sentIds = l.images.mapTo(HashSet()) { it.id } + l.files.map { it.id }
        act(null, after = {
            awaited?.let { p -> pending.update { it + p } }
            // Only what was sent goes: text typed and attachments added while it went stay.
            val now = local.value
            val rest = when {
                now.reply == l.reply -> ""
                now.reply.startsWith(l.reply) -> now.reply.substring(l.reply.length).trimStart()
                else -> now.reply
            }
            val images = now.images.filter { it.id !in sentIds }
            val files = now.files.filter { it.id !in sentIds }
            forgetAll()
            if (rest.isBlank() && images.isEmpty() && files.isEmpty()) {
                local.update { it.copy(reply = "", selStart = -1, selEnd = -1, images = emptyList(), files = emptyList(), replyEdit = it.replyEdit + 1) }
                drafts.clear(draftKey)
            } else {
                local.update { it.copy(reply = rest, selStart = rest.length, selEnd = rest.length, images = images, files = files, replyEdit = it.replyEdit + 1) }
                saveDraft()
            }
        }) {
            repo.reply(currentId, text, l.images)
        }
    }

    fun togglePin() {
        val s = ui.value.session ?: return
        act(if (s.pinned) "Unpinned" else "Pinned") { repo.pin(currentId, !s.pinned) }
    }

    fun rename(name: String) = act("Renamed") { repo.rename(currentId, name) }

    /** Move the session to [to] (a machine, `@remote` or `@local`); its progress shows on the session. */
    fun move(to: String) = act(null) {
        val started = repo.move(currentId, to)
        _messages.tryEmit("Moving to ${started.to.ifEmpty { to }}…")
    }

    /** The flag dismissed on this screen, while it can be taken back. */
    val dismissed: StateFlow<Dismissals.Held?> = repo.dismissals.heldBy(this).stateIn(viewModelScope, SharingStarted.Eagerly, null)

    /** Why a dismissal was refused (the flag is back). */
    val refusedDismissals: Flow<String> = repo.dismissals.refused

    /** Dismiss the session's flag: the server's own, so also while its machine is offline. */
    fun dismissFlag() {
        ui.value.session?.let { repo.dismissals.dismiss(it, by = this) }
    }

    fun undoDismiss() = repo.dismissals.undo(by = this)

    /** The screen is left: what was dismissed on it goes now. */
    fun sendDismissed() = repo.dismissals.sendNow(by = this)

    /** Give up the move the session is in (it stays where it is). */
    fun abortMove() {
        val m = ui.value.session?.moving ?: return
        act("Aborting the move…") { repo.abortMove(currentId, m.moveId) }
    }

    // --- Rewind (as Claude Code's Esc Esc): the flow outlives this screen, see [SessionRewind].

    /** This session's rewind: the sheet, a rewind running, its result. */
    val rewind: SessionRewind = rewinds?.of(sessionId) ?: SessionRewind(sessionId, viewModelScope, { connection.api() }, drafts)

    private val _focusComposer = MutableSharedFlow<Unit>(extraBufferCapacity = 1)

    /** Emits when the composer should take the focus (a rewound prompt was put in it). */
    val focusComposer: SharedFlow<Unit> = _focusComposer

    /** This screen's composer, for a finished rewind's prompt (see [SessionRewind]). */
    private val rewound = object : RewindComposer {
        override fun text() = local.value.reply

        /** The prompt replaces the composer's text (without its attachments), with the keyboard up. */
        override fun put(text: String) {
            putText(text, text.length, text.length, bump = true)
            saveDraft()
            _focusComposer.tryEmit(Unit)
        }

        override fun rewound(out: RewindOutcome?) {
            // A live stream gets the reset pushed; a broken one catches up with it on reconnecting.
            if (out == null || out.mode.conversation) transcriptRepo.reconnect()
        }
    }

    // --- Files uploaded to the session's folder: they outlive this screen, see [SessionUploads].

    /** This session's uploads; null without the app-wide [Uploads] (tests). */
    private val upload: SessionUploads? = uploads?.of(sessionId)

    /** An upload's tag goes in at the cursor, in line with the text, like an image's. */
    private val uploadComposer = object : UploadComposer {
        override fun add(name: String, mime: String, size: Long?): Int {
            val (put, id) = local.value.toDraft().withUpload(name, mime, size, after = setAside())
            local.update { it.withDraft(put).copy(replyEdit = it.replyEdit + 1) }
            saveNow()
            return id
        }

        override fun done(id: Int, path: String, size: Long) {
            local.update { it.withDraft(it.toDraft().withUploadDone(id, path, size)) }
            removed[id]?.let { r -> r.file = r.file?.copy(path = path, size = size, error = null) }
            saveNow()
        }

        override fun failed(id: Int, error: String) {
            local.update { it.withDraft(it.toDraft().withUploadFailed(id, error)) }
            removed[id]?.let { r -> r.file = r.file?.let { f -> if (f.path == null) f.copy(error = error) else f } }
            saveNow()
        }

        override fun shared(s: dev.pooltime.core.Shared) {
            val put = local.value.toDraft().withShared(s, session = true, after = setAside())
            local.update { it.withDraft(put).copy(replyEdit = it.replyEdit + 1) }
            saveNow()
        }
    }

    /** Upload a picked or shared file to the session's folder; its tag goes in at the cursor. */
    fun uploadFile(source: UploadSource) {
        upload?.start(source)
    }

    init {
        upload?.composer = uploadComposer
        // A draft's tags of attachments it no longer has are plain text; an upload that was going
        // when the app stopped is gone with its file.
        local.update { l ->
            val present = tokensIn(l.reply, l.tags()).mapTo(HashSet()) { it.id }
            l.copy(
                images = l.images.filter { it.id in present },
                files = l.files.filter { it.id in present }.map { f -> if (!f.done && !f.failed && upload?.knows(f.id) != true) f.copy(error = UPLOAD_INTERRUPTED) else f },
            )
        }
        rewind.composer = rewound
        viewModelScope.launch { ui.map { it.session?.machine }.distinctUntilChanged().collect { m -> if (m != null) rewind.machine = m } }
        // Offline: the transcript is not followed; back live: followed again (if on screen), by itself.
        viewModelScope.launch { ui.map { it.offline != null }.distinctUntilChanged().collect(::onOffline) }
        // A change the agent held for the turn's end that then failed: said once, as it comes.
        viewModelScope.launch {
            var seen: Long? = null
            var first = true
            ui.map { it.session?.modelInfo }.distinctUntilChanged().collect { info ->
                val p = info?.pending?.takeIf { it.error != null }
                if (p != null && p.since != seen && !first) _messages.tryEmit(modelFailedMessage(choiceLabel(info, p.model, p.effort)))
                if (info != null) first = false
                seen = p?.since ?: seen
            }
        }
    }

    /** A menu offering a rewind opened: learn (or refresh) whether the machine can. */
    fun checkRewind() {
        if (ui.value.machine?.capabilities?.contains(Capability.REWIND) == true) rewind.check()
    }

    /** Open the rewind picker; with [target] (a prompt's uuid) at that prompt's modes. */
    fun openRewind(target: String? = null) = rewind.open(target)

    fun chooseRewind(mode: RewindMode) = rewind.choose(mode, liveBusy = ui.value.session?.let(::runningTurn) == true)
    /**
     * Change the session's model and/or effort ([model] `sonnet`, [effort] `low`; null keeps one,
     * `default` goes back to the profile's). The button spins while it goes; the answer says when it
     * applies (a snackbar), a failure shows on the button and in the sheet.
     */
    fun changeModel(model: String?, effort: String?) {
        if (model == null && effort == null) return
        // The op itself, not `ui` (combined from it, so a dispatch late): a second tap right after
        // the first must see the first.
        if (modelOp.value is ModelOp.Sending) return
        ui.value.model as? ModelControl.Shown ?: return
        val info = ui.value.session?.modelInfo ?: return
        offlineNote()?.let {
            _messages.tryEmit(it)
            return
        }
        val to = choiceLabel(info, model, effort)
        modelOp.value = ModelOp.Sending(model, effort)
        viewModelScope.launch {
            try {
                val out = repo.setModel(currentId, model, effort)
                modelOp.value = null
                _messages.tryEmit(modelChangeMessage(out.result.modelChange, to))
            } catch (e: CancellationException) {
                modelOp.value = null
                throw e
            } catch (e: Exception) {
                val now = repo.state.value.snapshot?.let { follower.peek(listed(it)) }?.modelInfo ?: info
                modelOp.value = ModelOp.Failed(model, effort, e.message ?: "failed", now.modelFlag, now.effortFlag)
                _messages.tryEmit(modelFailedMessage(to))
            }
        }
    }

    fun stop() = act("Stopped") { repo.stopSession(currentId) }
    fun remove() = act("Removed", after = { _closed.tryEmit(Unit) }) { repo.removeSession(currentId) }
}

/** [reply] with [choice] put in: the choice alone in an empty reply, else on a new line after it. */
/** How long an attachment whose tag left the reply is kept, so pasting the tag back brings it back. */
const val REMOVED_GRACE_MS = 2 * 60_000L

/** Every session the fleet lists: live, then those of offline machines (never both). */
private fun listed(snap: dev.pooltime.core.proto.Snapshot): List<FleetSession> =
    if (snap.offlineSessions.isEmpty()) snap.sessions else snap.sessions + snap.offlineSessions

/** What a command that failed while its session was missing from the fleet says. */
const val GONE_MESSAGE = "This session is no longer in the fleet: it was removed or its machine went offline."

fun withChoice(reply: String, choice: String): String =
    if (reply.isBlank()) choice else reply.trimEnd() + "\n" + choice
