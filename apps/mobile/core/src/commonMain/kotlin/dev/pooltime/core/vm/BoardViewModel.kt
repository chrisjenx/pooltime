package dev.pooltime.core.vm

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.pooltime.core.board.AnswerStep
import dev.pooltime.core.board.Board
import dev.pooltime.core.board.BoardAnswer
import dev.pooltime.core.board.BoardCache
import dev.pooltime.core.board.BoardInfo
import dev.pooltime.core.board.BoardOption
import dev.pooltime.core.board.BoardPicture
import dev.pooltime.core.board.BoardQuestion
import dev.pooltime.core.board.BoardUnreadable
import dev.pooltime.core.board.Boards
import dev.pooltime.core.board.PictureKey
import dev.pooltime.core.board.PictureState
import dev.pooltime.core.board.SessionAnswers
import dev.pooltime.core.board.Unsent
import dev.pooltime.core.board.boardOf
import dev.pooltime.core.board.parseBoard
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.repo.SessionsState
import dev.pooltime.core.sessions.SessionFollower
import dev.pooltime.core.sessions.offlineMark
import dev.pooltime.core.util.nowMs
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout

/** Where a question stands for its owner. */
enum class Stand {
    /** Needs an answer. */
    Asks,

    /** The owner typed words for it, and it is no longer asked. */
    Unsent,

    /** Answered here; the board still has it open. */
    OnItsWay,

    /** Answered; the session that asked doesn't have it yet. */
    Kept,
}

data class BoardItem(
    val id: String,
    /** The question's text. */
    val asked: String,
    val stand: Stand,
    /** Null for [Stand.Unsent]. */
    val question: BoardQuestion? = null,
    /** What was answered here: under way, or (while it [Stand.Asks]) failed or perhaps not arrived. */
    val answer: BoardAnswer? = null,
    val unsent: Unsent? = null,
)

data class BoardUi(
    /** What the session's row says; null for a session without a board. */
    val info: BoardInfo? = null,
    /** Whose board it is: what the screen calls the session. */
    val name: String = "",
    /** The list was read at least once (or the device had a copy). */
    val loaded: Boolean = false,
    /** Those that need an answer first, in the board's order; then the rest ([Stand]). */
    val items: List<BoardItem> = emptyList(),
    /** The one shown; null when nothing needs its owner. */
    val current: BoardItem? = null,
    /** Unix ms the list was read. */
    val at: Long? = null,
    /** Why the newest list isn't here; null when it is, or is on its way. */
    val error: String? = null,
    /** Nothing can be sent now: answers are off, and what is typed is kept. */
    val offline: Boolean = false,
    /** Something the owner should know that has no question to stand by (it is no longer asked). */
    val notice: String? = null,
    /** The sessions the fleet lists: an asker among them is a link. */
    val sessions: Set<String> = emptySet(),
    val machine: String = "",
) {
    val asks: List<BoardItem> get() = items.filter { it.stand == Stand.Asks }

    /** How many need an answer; what the row says until the list is read. */
    val waiting: Int get() = if (loaded) asks.size else info?.waiting ?: 0

    /** The answer that can still be taken back. */
    val holding: BoardItem? get() = items.firstOrNull { it.answer?.step == AnswerStep.Holding }

    /** An answer to another question than the one shown that did not (surely) go. */
    val failedElsewhere: BoardItem? get() = asks.firstOrNull { it.answer != null && it.id != current?.id }

    /** Nothing needs its owner. */
    val calm: Boolean get() = loaded && current == null
}

/**
 * A session's board: the questions it keeps for its owner, one at a time, and the answers given
 * here. The file is fetched when its version changes, never by polling. An answer is only ever
 * called taken once a newer board no longer has its question open ([dev.pooltime.core.board.BoardAnswers]).
 */
class BoardViewModel(
    private val sessionId: String,
    private val repo: SessionsRepository,
    private val connection: ConnectionRepository,
    boards: Boards,
    private val compute: CoroutineDispatcher = Dispatchers.Default,
    private val clock: () -> Long = ::nowMs,
) : ViewModel() {
    private val answers = boards.answers
    private val cache = boards.cache
    private val pictures = boards.pictures
    private val follower = SessionFollower(sessionId)
    private val _ui = MutableStateFlow(BoardUi())
    val ui: StateFlow<BoardUi> = _ui.asStateFlow()

    private var session: FleetSession? = null
    private var board: Board? = null
    private var version: String? = null

    /** The version last asked for: a failure is tried again after a wait, not on the next snapshot. */
    private var tried: String? = null
    private var readAt: Long? = null
    private var error: String? = null
    private var notice: String? = null

    /** The question [notice] is about. */
    private var noticeOf: String? = null

    /** The question shown, by id: a list that changes doesn't move its owner to another one. */
    private var selected: String? = null
    private var loading: Job? = null
    private var retry: Job? = null
    private var tries = 0
    private var live = false

    init {
        cache.load(sessionId)?.let { saved ->
            // It was read before it was kept.
            runCatching { parseBoard(saved.text) }.getOrNull()?.let {
                board = it
                version = saved.version
                readAt = saved.at
            }
        }
        onFleet(repo.state.value)
        viewModelScope.launch { repo.state.collect(::onFleet) }
        viewModelScope.launch { answers.of(sessionId).collect { refresh() } }
    }

    private fun listed(snap: Snapshot): List<FleetSession> = snap.sessions + snap.offlineSessions

    private fun onFleet(s: SessionsState) {
        follower.find(s.snapshot?.let(::listed), clock()).session?.let { session = it }
        val was = live
        live = s.link == Link.Live && session != null && offlineMark(s.snapshot, follower.id) == null
        if (live && !was) pictures.retry { it.session == follower.id }
        refresh()
        if ((live && !was) || boardOf(session)?.version != tried) {
            tries = 0
            fetch()
        }
    }

    /** Get the file if its version is another than the one shown. One at a time; the newest version wins. */
    private fun fetch() {
        val s = session ?: return
        val info = boardOf(s) ?: return
        if (!live || loading?.isActive == true) return
        tried = info.version
        if (info.version == version && board != null) {
            if (error != null) {
                error = null
                refresh()
            }
            return
        }
        retry?.cancel()
        loading = viewModelScope.launch {
            var again = false
            try {
                val api = connection.api() ?: error("not joined")
                val text = withTimeout(FETCH_MS) { api.file(s.machine, info.path, follower.id) }.decodeToString()
                val read = withContext(compute) { parseBoard(text) }
                onBoard(read, info.version)
                // After the words of questions that went are kept: the copy is what they are found by.
                cache.save(sessionId, BoardCache.Saved(text, info.version, readAt ?: clock()), repo.state.value.snapshot?.let(::listed).orEmpty().map { it.sessionId })
                tries = 0
            } catch (e: TimeoutCancellationException) {
                error = "${s.machine} didn't send it in ${FETCH_MS / 1000} s"
                again = true
            } catch (e: CancellationException) {
                throw e
            } catch (e: BoardUnreadable) {
                error = e.message
            } catch (e: Exception) {
                error = e.message ?: "it could not be read"
                again = true
            }
            loading = null
            refresh()
            when {
                // It changed again meanwhile.
                boardOf(session)?.version != tried -> {
                    tries = 0
                    fetch()
                }
                again && tries < RETRIES.size -> {
                    val wait = RETRIES[tries++]
                    retry = viewModelScope.launch {
                        delay(wait)
                        fetch()
                    }
                }
            }
        }
    }

    /** Ask for the list again now. */
    fun reload() {
        tries = 0
        retry?.cancel()
        error = null
        refresh()
        fetch()
    }

    private fun onBoard(next: Board, nextVersion: String) {
        val shown = _ui.value.current
        val order = _ui.value.items
        val dropped = answers.onBoard(sessionId, next, board)
        board = next
        version = nextVersion
        readAt = clock()
        error = null
        val open = next.questions.filter { it.open }.map { it.id }.toSet()
        val gone = shown?.takeIf { it.stand == Stand.Asks && it.answer?.step != AnswerStep.Unsure && next.questions.none { q -> q.id == it.id } }
        val now = items()
        // The one shown went: its words when some were typed, else the next one in line (not the first).
        val left = shown?.takeIf { now.none { i -> i.id == it.id } }?.let { s -> now.firstOrNull { it.unsent?.question == s.id } }
        // Asked again: it isn't gone after all.
        if (noticeOf in open) notice = null
        dropped.lastOrNull { it.question != left?.unsent?.question }?.let {
            noticeOf = it.question
            notice = when {
                it.question in open -> "“${it.label}” was not sent, as this was asked again: ${it.asked}"
                it.words != null -> "${noLongerAsked(it.asked)} Your words are kept in the list."
                else -> noLongerAsked(it.asked)
            }
        } ?: gone?.takeIf { left == null }?.let {
            noticeOf = it.id
            notice = noLongerAsked(it.asked)
        }
        if (shown != null && now.none { it.id == shown.id }) selected = left?.id ?: after(shown.id, order)
        refresh()
    }

    private fun noLongerAsked(asked: String) = "No longer asked: $asked"

    private fun items(): List<BoardItem> {
        val given: SessionAnswers = answers.of(sessionId).value
        val questions = board?.questions.orEmpty()
        val asks = mutableListOf<BoardItem>()
        val way = mutableListOf<BoardItem>()
        for (q in questions) if (q.open) {
            val a = given.of(q.id)
            if (a?.underWay == true) way += BoardItem(q.id, q.text, Stand.OnItsWay, q, a) else asks += BoardItem(q.id, q.text, Stand.Asks, q, a)
        }
        return asks.sortedBy { !it.question!!.prepared } +
            given.unsent.map { BoardItem("unsent:${it.question}:${it.words.hashCode()}", it.asked, Stand.Unsent, unsent = it) } +
            way +
            questions.filter { it.kept }.map { BoardItem(it.id, it.text, Stand.Kept, it) }
    }

    /** What to show once [id] needs nothing: the next that asks after it in [order], else the first. */
    private fun after(id: String, order: List<BoardItem>): String? {
        val asks = items().filter { it.stand == Stand.Asks && it.id != id }.map { it.id }
        val at = order.indexOfFirst { it.id == id }
        return order.drop(at + 1).firstOrNull { it.id in asks }?.id ?: asks.firstOrNull()
    }

    private fun refresh() {
        val items = items()
        val current = items.firstOrNull { it.id == selected }
            ?: items.firstOrNull { it.stand == Stand.Asks }
            ?: items.firstOrNull { it.stand == Stand.Unsent }
        selected = current?.id
        val info = boardOf(session)
        val snap = repo.state.value.snapshot
        val link = repo.state.value.link
        _ui.value = BoardUi(
            info = info,
            name = board?.title?.ifBlank { null } ?: info?.title?.ifBlank { null } ?: session?.name.orEmpty(),
            loaded = board != null,
            items = items,
            current = current,
            at = readAt,
            error = error,
            // Connecting is not offline: an answer waits its 5 seconds first.
            offline = link is Link.Reconnecting || link is Link.Failed || offlineMark(snap, follower.id) != null,
            notice = notice,
            sessions = snap?.let(::listed).orEmpty().mapTo(HashSet()) { it.sessionId },
            machine = session?.machine.orEmpty(),
        )
    }

    /** Show the item [id]; null for whatever needs its owner first. */
    fun select(id: String?) {
        selected = id
        refresh()
    }

    /** One item on or back ([by] 1 or -1). */
    fun step(by: Int) {
        val items = _ui.value.items
        val at = items.indexOfFirst { it.id == selected }
        items.getOrNull(at + by)?.let { select(it.id) }
    }

    fun pick(q: BoardQuestion, option: BoardOption) = answered(q) { answers.pick(sessionId, q, option, follower.id) }

    fun say(q: BoardQuestion, words: String) {
        if (words.isNotBlank()) answered(q) { answers.say(sessionId, q, words, follower.id) }
    }

    /** The next question shows at once, while this answer can still be taken back. */
    private fun answered(q: BoardQuestion, give: () -> Unit) {
        // Nothing can go now (the screen has its buttons off).
        if (_ui.value.offline) return
        val order = _ui.value.items
        notice = null
        give()
        selected = after(q.id, order)
        refresh()
    }

    /** Take back the answer that has not gone yet, and show its question. */
    fun undo() {
        answers.undo(sessionId)?.let(::select)
    }

    /** The questions are left (another screen, the chat, the app): what was answered goes now. */
    fun leave() = answers.sendNow(sessionId, follower.id)

    /** Send the answer to [question] again; words changed since are what goes. */
    fun again(question: String) {
        val item = _ui.value.items.firstOrNull { it.id == question }
        val q = item?.question
        val typed = words(question).trim()
        if (q != null && item.stand == Stand.Asks && item.answer?.words != null && typed.isNotEmpty() && typed != item.answer.words) say(q, typed)
        else answers.again(sessionId, question, follower.id)
    }

    fun words(question: String): String = answers.words(sessionId, question)

    fun type(question: String, words: String) = answers.type(sessionId, question, words)

    fun discard(unsent: Unsent) = answers.discard(sessionId, unsent)

    /**
     * The session waits at a dialog of its own, which would take the next reply as its answer. Where
     * its machine tells such a dialog, the outbox holds the answer back by itself.
     */
    fun dialogOpen(open: Boolean) = answers.dialogOpen(sessionId, open && session?.dialogHook == null)

    fun noticed() {
        notice = null
        refresh()
    }

    fun picture(q: BoardQuestion, p: BoardPicture): StateFlow<PictureState> = pictures.of(key(q, p))

    fun retryPicture(q: BoardQuestion, p: BoardPicture) = key(q, p).let { k -> pictures.retry { it == k } }

    private fun key(q: BoardQuestion, p: BoardPicture) = PictureKey(session?.machine.orEmpty(), follower.id, p.path, "${q.id}@${q.at}")

    private companion object {
        /** A board is at most 256 KiB. */
        const val FETCH_MS = 30_000L

        /** Waits before a list that could not be fetched is tried again by itself. */
        val RETRIES = listOf(2_000L, 5_000L, 15_000L, 30_000L)
    }
}
