package dev.pooltime.core.vm

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.pooltime.core.proto.TranscriptEntry
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.PastedImage
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.Dismissals
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.repo.TranscriptCache
import dev.pooltime.core.repo.TranscriptRepository
import dev.pooltime.core.repo.TranscriptState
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
import dev.pooltime.core.drafts.PlanDraft
import dev.pooltime.core.drafts.QuestionDraft
import dev.pooltime.core.drafts.clearPlanDraft
import dev.pooltime.core.drafts.clearQuestionDraft
import dev.pooltime.core.drafts.planDraft
import dev.pooltime.core.drafts.questionDraft
import dev.pooltime.core.drafts.questionDraftStale
import dev.pooltime.core.drafts.savePlanDraft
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
import dev.pooltime.core.transcript.ToolKind
import dev.pooltime.core.transcript.Trigger
import dev.pooltime.core.transcript.apply
import dev.pooltime.core.transcript.buildItems
import dev.pooltime.core.transcript.Row
import dev.pooltime.core.transcript.groupTools
import dev.pooltime.core.transcript.mentionSuggestions
import dev.pooltime.core.transcript.sessionCommands
import dev.pooltime.core.transcript.openPlan
import dev.pooltime.core.transcript.questionsOf
import dev.pooltime.core.transcript.openQuestion
import dev.pooltime.core.transcript.Picks
import dev.pooltime.core.transcript.onlyInSession
import dev.pooltime.core.transcript.questionNow
import dev.pooltime.core.transcript.standsIn
import dev.pooltime.core.transcript.takesNoText
import dev.pooltime.core.transcript.closingChoices
import dev.pooltime.core.sessions.asks
import dev.pooltime.core.sessions.OfflineMark
import dev.pooltime.core.sessions.offlineMark
import dev.pooltime.core.sessions.offlineMessage
import dev.pooltime.core.net.machineOffline
import dev.pooltime.core.outbox.DialogAnswer
import dev.pooltime.core.outbox.OutMessage
import dev.pooltime.core.outbox.OutState
import dev.pooltime.core.outbox.Outbox
import dev.pooltime.core.outbox.Delivery
import dev.pooltime.core.outbox.SHOWS_WITHIN_MS
import dev.pooltime.core.outbox.Surroundings
import dev.pooltime.core.outbox.answeredElsewhere
import dev.pooltime.core.outbox.arrivals
import dev.pooltime.core.outbox.PLAN_APPROVED
import dev.pooltime.core.outbox.PLAN_REFUSED
import dev.pooltime.core.outbox.asksOwner
import dev.pooltime.core.outbox.mayBeThere
import dev.pooltime.core.outbox.stuck
import dev.pooltime.core.outbox.deliveryOf
import dev.pooltime.core.outbox.keptItems
import dev.pooltime.core.outbox.reaches
import dev.pooltime.core.outbox.saying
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
import kotlinx.coroutines.flow.shareIn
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
import dev.pooltime.core.repo.NewsReader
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
    /** It takes its answer only in the session itself ([dev.pooltime.core.transcript.onlyInSession]). */
    val onlyInSession: Boolean = false,
    /** A message is no answer to it, and waits until it is over ([dev.pooltime.core.transcript.takesNoText]). */
    val takesNoText: Boolean = false,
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
    private val clock: () -> Long = ::nowMs,
    /** What was sent from here and the conversation doesn't show yet. */
    private val outbox: Outbox = Outbox(drafts.driver, repo, drafts.scope, clock),
    uploads: Uploads? = null,
    private val news: NewsReader? = null,
) : ViewModel() {
    private val draftKey = DraftKeys.session(sessionId)

    /** The open session across snapshots, followed to a new id if the same job turns up under one. */
    private val follower = SessionFollower(sessionId)

    /** The id commands go to: the session's id now (the agent takes the one it was opened with too). */
    private val currentId: String get() = follower.id

    /** Bumped to look for a missing session again once its grace is over. */
    private val recheck = MutableStateFlow(0)
    private var recheckJob: Job? = null
    private val transcriptRepo = TranscriptRepository(connection, sessionId, viewModelScope, log = ::debugLog, cache = cache, io = compute)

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

    /** Bumped when a kept message's words may change with nothing but time passing. */
    private val tick = MutableStateFlow(0)

    /** The session has left the fleet, as [ui] says. */
    @kotlin.concurrent.Volatile
    private var goneNow = false

    /** Of [all] kept messages, this session's. */
    private fun mine(all: List<OutMessage>): List<OutMessage> = all.filter { it.session == currentId || it.session == sessionId }

    /** The question or plan the session waits at, by its call. */
    private fun openCard(items: List<Item>): String? = (questionNow(sessionNow(), items) ?: openPlan(items))?.id

    /** The session as it is listed; null while it isn't, or offline. */
    private fun sessionNow(): FleetSession? {
        val snap = repo.state.value.snapshot ?: return null
        return follower.peek(listed(snap))?.takeIf { offlineMark(snap, follower.id) == null }
    }

    /** The conversation's own rows, without the kept messages after them. */
    private fun shown(): List<Item> = transcript.value.items.filterNot { it is Item.UserText && it.pending }

    /** Rows, subagent rows and parsed markdown: rebuilt only when entries change (not on every snapshot). */
    private class Built(
        val items: List<Item>,
        val rows: List<Row>,
        val subagents: Map<String, List<Item>>,
        val markdown: Map<String, List<MdBlock>>,
        val background: List<BackgroundItem>,
        /** What they were built from: the state's own entries may be newer. */
        val entries: List<TranscriptEntry>,
    )

    /** Whether [b] is the conversation as the server has it now, not this device's copy or one from before a reconnect. */
    private fun current(b: Built, t: TranscriptState): Boolean = t.loaded && !t.cached && t.link == Link.Live && b.entries === t.entries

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
            Built(items, rows, subs, md, backgroundWork(items), entries)
        }
        .flowOn(compute)
        // Made once for all who read it.
        .shareIn(viewModelScope, SharingStarted.Eagerly, replay = 1)

    val transcript: StateFlow<TranscriptUi> = combine(transcriptRepo.state, built, outbox.messages, repo.state, tick) { t, b, all, sessions, _ ->
        // Offline: what it was doing is not known now, so nothing runs and no card or chip is offered.
        val offline = offlineMark(sessions.snapshot, follower.id) != null
        val session = follower.peek(sessions.snapshot?.let(::listed))?.takeUnless { offline }
        val items = b.items
        val working = session?.let(::runningTurn) == true && !t.cached
        val sent = mine(all)
        // Those the conversation shows by now are about to leave the outbox ([settle]).
        val arrived = arrivals(sent, items)
        val kept = sent.filter { it.id !in arrived }
        // A card stays away while an answer to it is kept; one that was refused brings it back.
        val done = kept.filter { it.state != OutState.Refused }.mapNotNullTo(HashSet()) { it.card }
        // A pending question holds Claude Code's turn, but its job file often still says
        // "working" (not "blocked"), so a running session counts too; a finished one does not.
        val live = session?.let { asks(it) || it.state == SessionState.Working || it.state == SessionState.Unknown } ?: !offline
        // Choices in plain text: only once the turn ended (the session waits, idles or is done). A
        // flag says nothing of the turn.
        val idle = session?.let { workGroup(it) != Group.Working } ?: false
        // A cached copy may be behind: no cards or chips from it until the server answers.
        val asked = questionNow(session, items)
        val question = asked?.takeIf { live && it.id !in done && !t.cached }
        val plan = openPlan(items)?.takeIf { live && it.id !in done && !t.cached }
        val open = (asked ?: openPlan(items))?.id?.takeIf { current(b, t) }
        val now = clock()
        val offlineAt = offlineMark(sessions.snapshot, follower.id)
        val first = kept.firstOrNull { m ->
            m.state == OutState.Sending || (m.state == OutState.Waiting && !outbox.held(m) && (m.card != null || session?.let { m.refused || !outbox.waitsForQuestion(m, it) } != false))
        }?.id
        val waiting = keptItems(kept, session?.machine ?: follower.last?.machine.orEmpty()) { m ->
            val reaches = t.loaded && !t.cached && (t.before == null || reaches(m, items))
            val card = question?.let { questionsOf(it.input).firstOrNull()?.question }
            deliveryOf(m, Surroundings(session, offlineAt, sessions.link, question != null, open, reaches, now, goneNow, first, outbox.held(m), outbox.guards(m.session), card))
        }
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
                onlyInSession = onlyInSession(session, question),
                takesNoText = takesNoText(question),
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

    /** The messages whose time to show up is being waited for. Above what follows: [settle] can run before the rest of this is there. */
    private val timed = HashSet<String>()

    /** The rows last looked through for the words of kept messages, and those messages. */
    private var looked: List<Item>? = null
    private var lookedFor: Set<String> = emptySet()

    /** Older pages loaded to find a kept message. */
    private var lookedBack = 0

    init {
        viewModelScope.launch {
            transcript.collect { t ->
                for (i in t.items) if (i is Item.UserText) i.kept?.let { outbox.unseen(it.id, it.delivery == Delivery.NotSeen) }
            }
        }
        viewModelScope.launch { combine(built, outbox.messages, transcriptRepo.state, repo.state, tick) { b, all, t, _, _ -> Triple(b, mine(all), t) }.collect { (b, sent, t) -> settle(b, sent, t) } }
    }

    /** Let go of the kept messages the conversation shows, and look further back for the others. */
    private fun settle(b: Built, sent: List<OutMessage>, t: TranscriptState) {
        val items = b.items
        val open = openCard(items)
        outbox.shows(currentId, open.takeIf { current(b, t) })
        if (current(b, t)) forget(items)
        if (sent.isEmpty()) return
        val arrived = arrivals(sent, items)
        for ((session, of) in sent.filter { it.id in arrived }.groupBy { it.session }) outbox.arrived(session, of.associate { it.id to arrived.getValue(it.id) })
        val left = sent.filter { it.id !in arrived }
        for (m in left) {
            if (!mayBeThere(m) && (items !== looked || m.id !in lookedFor)) outbox.notThese(m.id, saying(items, m.text))
            if (t.loaded && !t.cached && answeredElsewhere(m, items)) outbox.over(m)
        }
        looked = items
        lookedFor = left.mapTo(HashSet()) { it.id }
        // Sent long ago: it may be on an older page.
        val tried = left.filter { it.tries > 0 && it.state != OutState.Refused }
        if (t.loaded && !t.cached && t.before != null && !t.loadingOlder && t.olderError == null && lookedBack < LOOK_BACK && tried.any { !reaches(it, items) }) {
            lookedBack++
            loadOlder()
        }
        // Once more when a message's time to show up is over: nothing else may change by then.
        for (m in tried) {
            val at = m.takenAt?.takeIf { m.state == OutState.Taken && timed.add(m.id) } ?: continue
            viewModelScope.launch {
                delay(maxOf(0, at + SHOWS_WITHIN_MS - clock()) + 1)
                tick.update { it + 1 }
            }
        }
    }

    /**
     * Picks for a question, and words about a plan, that [items] no longer have open (answered elsewhere,
     * the turn ended, or another one came) go. Only by the server's word, with the rows built from it. Also
     * while a card is away because an answer to it is kept, they stay: that can be taken back.
     */
    private fun forget(items: List<Item>) {
        drafts.planDraft(sessionId)?.let { if (questionDraftStale(it.callId, openPlan(items)?.id, settled = true)) drafts.clearPlanDraft(sessionId) }
        val saved = drafts.questionDraft(sessionId) ?: return
        // Only the session's own word tells of one the conversation doesn't have.
        // It doesn't while something is in front of that.
        val known = !standsIn(saved.callId) || sessionNow()?.let { it.question != null || !asks(it) } == true
        if (questionDraftStale(saved.callId, questionNow(sessionNow(), items)?.id, settled = known)) drafts.clearQuestionDraft(sessionId)
    }

    /** The screen is visible: the transcript follows then, unless the session's machine is offline. */
    @kotlin.concurrent.Volatile
    private var visible = false

    /** Whether the session was listed offline at the last snapshot looked at. */
    @kotlin.concurrent.Volatile
    private var offlineNow = false

    /** Sees the session's news while its screen is open. */
    private var newsOpened: Job? = null

    /** Follow the live transcript while the screen is visible (only the device's copy while offline). */
    fun startTranscript() {
        visible = true
        newsOpened?.cancel()
        newsOpened = news?.opened { currentId }
        if (offlineNow) transcriptRepo.showCache() else transcriptRepo.start()
    }

    /** Retry the conversation now (it failed or is taking long); nothing while offline. */
    fun retryTranscript() {
        if (visible && !offlineNow) transcriptRepo.retry()
    }

    fun stopTranscript() {
        visible = false
        newsOpened?.cancel()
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
        val change: (SessionDetailUi) -> SessionDetailUi = {
            it.copy(
                reply = text, selStart = selStart, selEnd = selEnd,
                images = (it.images.filter { i -> i.id in present } + back.values.mapNotNull { r -> r.image }).sortedBy { i -> i.id },
                files = (it.files.filter { f -> f.id in present } + back.values.mapNotNull { r -> r.file }).sortedBy { f -> f.id },
            )
        }
        if (bump) edit(change) else local.update(change)
    }

    /**
     * Change the reply from here, not by typing: the field takes it over. The suggestions were for the
     * text as it was typed and go, so that none is put into a text it doesn't fit.
     */
    private fun edit(change: (SessionDetailUi) -> SessionDetailUi) {
        trigger = null
        lookup?.cancel()
        local.update { change(it).copy(suggestions = emptyList(), replyEdit = it.replyEdit + 1) }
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
        news?.left(currentId)
        if (rewind.composer === rewound) rewind.composer = null
        if (upload?.composer === uploadComposer) upload.composer = null
        forgetAll()
        drafts.flush()
        outbox.shows(currentId, null)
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
        if (goneNow != found.gone) {
            goneNow = found.gone
            tick.update { it + 1 }
        }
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
        edit { it.copy(reply = text, selStart = text.length, selEnd = text.length) }
        saveDraft()
    }

    /**
     * Answer question (or plan) [card] with [text]; [answers] is what was picked for each of the
     * question's questions. Kept until the conversation shows it, as a message is ([Outbox]). It is for
     * the card it was given on and no other: another may have come this very moment.
     */
    fun answer(card: ToolCall, text: String, answers: List<DialogAnswer> = emptyList()) {
        if (text.isBlank()) return
        // The picks (or the words about a plan) stay with the card, for when the answer is taken back.
        drafts.flush()
        keep(text.trim(), emptyList(), answers, card)
    }

    /** Put [text] in the outbox, for question or plan [card], else for the one open now if one is; false when it can't be kept. */
    private fun keep(text: String, images: List<PastedImage>, answers: List<DialogAnswer> = emptyList(), card: ToolCall? = null): Boolean {
        val t = transcript.value
        val items = shown()
        val s = ui.value.session
        // One that takes no message as its answer holds it back until it is over.
        val message = card == null && t.takesNoText
        val of = card?.let { inConversation(it, items) } ?: if (message) null else t.question ?: t.plan
        return keeping {
            // Nothing is taken from the composer or the card when it fails.
            outbox.add(
                OutMessage(
                    outbox.id(), currentId, s?.jobId.orEmpty(), s?.name.orEmpty(), text, createdAt = clock(),
                    card = of?.id, plan = of?.kind == ToolKind.ExitPlanMode,
                    dialog = of?.id, answers = answers,
                    asked = !message && s?.let(::asksOwner) == true,
                    // This device's own copy may lack what came since: the time tells then.
                    known = saying(items, text), after = items.lastOrNull()?.key?.takeIf { t.loaded && !t.cached },
                ),
                images,
            )
        }
    }

    /** [card], or its own call where it came into the conversation [items] after it was shown. */
    private fun inConversation(card: ToolCall, items: List<Item>): ToolCall {
        if (!standsIn(card.id)) return card
        fun asked(c: ToolCall) = questionsOf(c.input).map { it.question }
        return openQuestion(items)?.takeIf { asked(it) == asked(card) } ?: card
    }

    /** Send kept message [id], which waits for a question, and those above it: as the answer to it, or as none. */
    fun sendHeld(id: String, answer: Boolean) = outbox.press(id, answer)

    /** Send kept message [id] again, or now if it waits. */
    fun sendAgain(id: String) {
        val m = outbox.messages.value.firstOrNull { it.id == id } ?: return
        if (m.state == OutState.Waiting) return outbox.now(id)
        val items = shown()
        val t = transcript.value
        keeping { outbox.again(id, saying(items, m.text), items.lastOrNull()?.key?.takeIf { t.loaded && !t.cached }, openCard(items)) }
    }

    private val _undo = MutableSharedFlow<Undo>(extraBufferCapacity = 4)

    /** Something just done here that can be taken back for a moment. */
    class Undo(val said: String, val undo: () -> Unit)

    val undo: SharedFlow<Undo> = _undo

    fun deleteKept(id: String) {
        // One the session took only leaves this device, and Undo doesn't send it.
        val kept = outbox.takeBack(id, taken = true) ?: return tooLate()
        _undo.tryEmit(Undo("Message deleted") { keeping { outbox.putBack(kept) } })
    }

    /** Writes a message to the disk, or says why it can't be; then nothing has changed. */
    private fun keeping(write: () -> Unit): Boolean = try {
        write()
        true
    } catch (e: Exception) {
        _messages.tryEmit("Couldn't keep the message on this phone: ${e.message ?: "no space left?"}")
        false
    }

    /** Whether the session took kept message [id] and never showed it. */
    private fun neverShown(id: String): Boolean =
        transcript.value.items.any { it is Item.UserText && it.kept?.id == id && it.kept.delivery.stuck }

    /** It went while its menu was open. */
    private fun tooLate() {
        _messages.tryEmit("Too late: it has just been sent")
    }

    /**
     * Edit kept message [id]: its words and images go in the composer, above what is typed there.
     * What was picked for a question that is still open goes back to its card instead.
     */
    fun editKept(id: String) {
        val m = outbox.messages.value.firstOrNull { it.id == id } ?: return
        if (m.state == OutState.Sending || (mayBeThere(m) && !neverShown(id))) return tooLate()
        val kept = Outbox.Kept(m, outbox.imagesOf(id))
        // The card still has the picks, or the words about a plan; an approval has none to edit.
        val words = if (m.plan) planDraft(m.card.orEmpty())?.takeIf { m.text == (PLAN_REFUSED + it.text).trim() } else null
        val onCard = if (m.plan) m.text == PLAN_APPROVED || words != null else m.answers.isNotEmpty() && questionDraft(m.card.orEmpty()) != null
        if (onCard && m.card == openCard(shown())) {
            // Where they can be edited at once.
            words?.let { savePlan(it.copy(open = true)) }
            return outbox.delete(id)
        }
        val before = local.value
        var next = nextAttachmentId(before.images.map { it.id }, before.files.map { it.id }, setAside())
        var text = m.text
        val images = kept.images.sortedByDescending { it.id }.map { i ->
            val to = next++
            text = text.replace(imageToken(i.id), "\u0000$to\u0000")
            i.copy(id = to)
        }.reversed()
        for (i in images) text = text.replace("\u0000${i.id}\u0000", imageToken(i.id))
        val typed = before.reply
        edit {
            it.copy(
                reply = if (typed.isBlank()) text else "$text\n\n$typed", selStart = text.length, selEnd = text.length,
                images = (it.images + images).sortedBy { i -> i.id },
            )
        }
        // In the draft first, so it is on the disk all the time.
        saveNow()
        outbox.delete(id)
        _focusComposer.tryEmit(Unit)
        val after = local.value.reply
        if (typed.isNotBlank()) _undo.tryEmit(
            Undo("Added above what you were typing") {
                // Sent, or written on, since.
                if (local.value.reply != after) return@Undo
                if (!keeping { outbox.putBack(kept) }) return@Undo
                edit { it.copy(reply = before.reply, selStart = before.selStart, selEnd = before.selEnd, images = before.images, files = before.files) }
                saveNow()
            },
        )
    }

    /**
     * What was picked on question card [callId] (and the tab shown), kept outside the screen so
     * switching sessions or the app being killed does not lose it; null when nothing was.
     */
    fun questionDraft(callId: String): QuestionDraft? = drafts.questionDraft(sessionId)?.takeIf { it.callId == callId }

    /** Keep what is picked on question card [callId] (until it is answered or no longer open). */
    fun saveQuestion(callId: String, picks: Picks, page: Int) {
        val draft = QuestionDraft(callId, picks, page)
        drafts.saveQuestionDraft(sessionId, draft)
        if (!draft.empty) repo.answerBegun(currentId, callId)
    }

    /** What was written about plan [callId], kept as [questionDraft] is; null when nothing was. */
    fun planDraft(callId: String): PlanDraft? = drafts.planDraft(sessionId)?.takeIf { it.callId == callId }

    fun savePlan(draft: PlanDraft) = drafts.savePlanDraft(sessionId, draft)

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
        edit {
            val id = nextAttachmentId(it.images.map { i -> i.id }, it.files.map { f -> f.id }, setAside())
            val put = insertInline(it.reply, it.selStart, it.selEnd, imageToken(id))
            it.copy(images = it.images + PastedImage(id, ext, base64), reply = put.text, selStart = put.cursor, selEnd = put.cursor)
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
        if (l.reply.isBlank()) return
        // Uploads are sent as paths: none may be going or failed (the screen disables Send and says why).
        if (sendBlockedBy(attachmentsOf(l.images, l.files, liveUploads.value)) != null) return
        val text = expandTokens(l.reply, l.files).trim()
        // One place at a time: it leaves the composer once it is kept, and is a bubble from then on.
        if (!keep(text, l.images)) return
        forgetAll()
        edit { it.copy(reply = "", selStart = -1, selEnd = -1, images = emptyList(), files = emptyList()) }
        drafts.clear(draftKey)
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
            edit { it.withDraft(put) }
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
            edit { it.withDraft(put) }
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

/** How many older pages are looked through for a message that was sent and isn't there. */
private const val LOOK_BACK = 10

/** Every session the fleet lists: live, then those of offline machines (never both). */
private fun listed(snap: dev.pooltime.core.proto.Snapshot): List<FleetSession> =
    if (snap.offlineSessions.isEmpty()) snap.sessions else snap.sessions + snap.offlineSessions

/** What a command that failed while its session was missing from the fleet says. */
const val GONE_MESSAGE = "This session is no longer in the fleet: it was removed or its machine went offline."

/** [reply] with [choice] on a line of its own, once: a second tap on its chip adds nothing. */
fun withChoice(reply: String, choice: String): String =
    if (reply.isBlank()) choice else if (reply.lines().any { it.trim() == choice.trim() }) reply else reply.trimEnd() + "\n" + choice
