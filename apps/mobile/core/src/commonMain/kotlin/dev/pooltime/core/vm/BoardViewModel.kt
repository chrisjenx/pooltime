package dev.pooltime.core.vm

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.pooltime.core.board.AnswerStep
import dev.pooltime.core.board.Board
import dev.pooltime.core.board.BoardAnswer
import dev.pooltime.core.board.BoardAnswers
import dev.pooltime.core.board.BoardInfo
import dev.pooltime.core.board.BoardOption
import dev.pooltime.core.board.BoardPicture
import dev.pooltime.core.board.BoardQuestion
import dev.pooltime.core.board.Boards
import dev.pooltime.core.board.Finished
import dev.pooltime.core.board.PictureKey
import dev.pooltime.core.board.PictureSource
import dev.pooltime.core.board.PictureState
import dev.pooltime.core.board.SaidLast
import dev.pooltime.core.board.SessionAnswers
import dev.pooltime.core.board.Unsent
import dev.pooltime.core.board.boardKey
import dev.pooltime.core.board.boardOf
import dev.pooltime.core.board.noticeLine
import dev.pooltime.core.board.picksFrom
import dev.pooltime.core.board.readsWhen
import dev.pooltime.core.board.sayable
import dev.pooltime.core.prompt.PromptStep
import dev.pooltime.core.prompt.Prompts
import dev.pooltime.core.prompt.SessionPrompts
import dev.pooltime.core.markdown.withoutMarks
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.repo.SessionsState
import dev.pooltime.core.sessions.SessionFollower
import dev.pooltime.core.sessions.offlineMark
import dev.pooltime.core.util.nowMs
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.merge
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlin.time.TimeSource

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

    /** A session that the board's looks after stands still at a permission prompt. */
    Prompt,

    /** That prompt can't be answered from here any more, but was on screen. */
    PromptOver,
}

/** The permission prompts of [session], one of those that the board's session looks after. */
data class PromptAt(val session: FleetSession, val prompts: SessionPrompts)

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
    /** When the session reads [answer], once it has it and while its row tells that. */
    val reads: String? = null,
    /** What a session stands still at, for [Stand.Prompt] and [Stand.PromptOver]. */
    val prompt: PromptAt? = null,
    /** What the fleet calls the session that asks, or that [answer] goes to; null when it lists none. */
    val asker: String? = null,
    /** Whose list it is on, where the questions of several are shown together. */
    val of: String? = null,
    /** For so long [answer] can be taken back (ms). */
    val holds: Long = BoardAnswers.HOLD_MS,
    /** What a session that an assistant looks after waits with, where this is that and no question of a list. */
    val need: dev.pooltime.core.needs.NeedShown? = null,
) {
    /** Waits for its owner. */
    val waits: Boolean get() = stand == Stand.Asks || stand == Stand.Prompt
}

data class BoardUi(
    /** What the session's row says; null for a session without a board. */
    val info: BoardInfo? = null,
    /** Whose board it is: what the screen calls the session. */
    val name: String = "",
    /** The list was read at least once (or the device had a copy). */
    val loaded: Boolean = false,
    /** Sessions that stand still first; then those that need an answer, in the board's order; then the rest ([Stand]). */
    val items: List<BoardItem> = emptyList(),
    /** The one shown; null when nothing needs its owner. */
    val current: BoardItem? = null,
    /** Unix ms the list was read. */
    val at: Long? = null,
    /** Why the newest list isn't here; null when it is, or is on its way. */
    val error: String? = null,
    /** Nothing can be sent now: answers are off, and what is typed is kept. */
    val offline: Boolean = false,
    /** Its session's machine is away: the list is as old as it says. What goes straight to another session still can ([offline] says so). */
    val away: Boolean = false,
    /** Something the owner should know that has no question to stand by: an answer that was not sent, or a question no longer asked. */
    val notice: String? = null,
    /** How many of its questions can't be shown here. */
    val unread: Int = 0,
    /** The sessions the fleet lists: an asker among them is a link. */
    val sessions: Set<String> = emptySet(),
    /** The session that asks [current], when the fleet lists it: what the question links to is on its machine. */
    val asker: FleetSession? = null,
    val machine: String = "",
    /** The last answer to a permission prompt that a session took, for a while. */
    val taken: PromptAt? = null,
    /** What the session that asks [current] in its text said last: an answer can go to just that. */
    val said: SaidLast? = null,
    /** The finished answer to [current], for its owner to send or not. */
    val finished: Finished? = null,
    /** They answered [current], and what its session said last is on its way: then [finished] shows. */
    val finishing: Boolean = false,
) {
    /** Picking [option] of [current] goes through the board's session, though an answer can go to the one that asks. */
    fun through(option: BoardOption): Boolean = said != null && current?.question?.let { !picksFrom(said, it, option) } == true

    /** So do [words]. */
    fun through(words: String): Boolean = said != null && words.isNotBlank() && !sayable(words)


    val asks: List<BoardItem> get() = items.filter { it.waits }

    /** How many need an answer; what the row says until the list is read. */
    val waiting: Int get() = if (loaded) asks.size else info?.waiting ?: 0

    /** The answer that can still be taken back. */
    val holding: BoardItem? get() = items.firstOrNull { it.answer?.step == AnswerStep.Holding }

    /** An answer to another question than the one shown that did not (surely) go. */
    val failedElsewhere: BoardItem? get() = asks.firstOrNull { it.answer?.underWay == false && it.id != current?.id }

    /** An answer to another question that is still on this phone: it goes by itself, but hasn't yet. */
    val waitingElsewhere: BoardItem? get() = items.firstOrNull { it.stand == Stand.OnItsWay && it.answer?.step == AnswerStep.Waiting && it.id != current?.id }

    /** There is nothing to answer here (but perhaps in the chat, see [unread]). */
    val calm: Boolean get() = loaded && current == null
}

/**
 * A session's board: the questions it keeps for its owner, one at a time, and the answers given
 * here. The board is read, and the answers are held against it, whether this screen is open or not
 * ([dev.pooltime.core.board.BoardReader], [dev.pooltime.core.board.BoardAnswers]).
 */
class BoardViewModel(
    sessionId: String,
    private val repo: SessionsRepository,
    boards: Boards,
    private val clock: () -> Long = ::nowMs,
    /** Counts ms, whatever the wall clock does. */
    private val ticks: () -> Long = TimeSource.Monotonic.markNow().let { { it.elapsedNow().inWholeMilliseconds } },
    /** The permission prompts of the sessions it looks after: they come first. */
    private val prompts: Prompts? = null,
) : ViewModel() {
    private val answers = boards.answers
    private val reader = boards.reader
    private val pictures = boards.pictures
    private val follower = SessionFollower(sessionId)
    private val _ui = MutableStateFlow(BoardUi())
    val ui: StateFlow<BoardUi> = _ui.asStateFlow()

    private var session: FleetSession? = null

    /** Whose board it is ([boardKey]). */
    private var key = sessionId
    private var following: Job? = null
    private var board: Board? = null
    private var notice: String? = null

    /** The question [notice] is about. */
    private var noticeOf: String? = null

    /** The question shown, by id: a list that changes doesn't move its owner to another one. */
    private var selected: String? = null
    private var live = false

    /** What [BoardUi.current] shows, and when ([ticks]) it came there without its owner's doing. */
    private var showing: List<Any?>? = null
    private var changed: Long? = null
    private var restored = false
    private var later: Job? = null

    /** What [BoardUi.finished] shows, and since when ([ticks]). */
    private var finished: Finished? = null
    private var finishedAt = 0L

    /** An answer they gave before it was known what the session that asks said last. */
    private class Tap(val q: BoardQuestion, val option: BoardOption?, val words: String?)
    private var tap: Tap? = null

    /** The sessions it looks after, each with its prompts' follower. */
    private val managed = HashMap<String, Job>()

    /** So many screens show them now. */
    private var screens = 0

    /** Those of [managed] whose prompts are watched: all of them while a screen shows them. */
    private val watched = HashSet<String>()

    init {
        find(repo.state.value)
        follow(session?.let(::boardKey) ?: key)
        refresh()
        viewModelScope.launch { repo.state.collect(::onFleet) }
    }

    private fun listed(snap: Snapshot): List<FleetSession> = snap.sessions + snap.offlineSessions

    private fun find(s: SessionsState) {
        follower.find(s.snapshot?.let(::listed), clock()).session?.let { session = it }
    }

    /** Show board [next]: the session was not known before, or is another job now. */
    private fun follow(next: String) {
        if (following != null) reader.unwatch(key)
        following?.cancel()
        key = next
        board = null
        reader.watch(key)
        following = viewModelScope.launch { merge(reader.reading(key), answers.of(key), answers.heard).collect { refresh() } }
    }

    private fun onFleet(s: SessionsState) {
        val was = source().takeIf { live }
        find(s)
        session?.let(::boardKey)?.takeIf { it != key }?.let(::follow)
        live = s.link == Link.Live && session != null && offlineMark(s.snapshot, follower.id) == null
        if (live && was != source()) pictures.retry(source()) { it.board == key }
        refresh()
    }

    override fun onCleared() {
        reader.unwatch(key)
        watched.toList().forEach(::unwatch)
        managed.clear()
    }

    /** Its screen is there: what the sessions it looks after ask is read, and in memory until [screenLeft]. */
    fun screenShown() {
        // A prompt store that is told to watch says at once what it knows, which [refresh]es this and
        // may change [managed]: never walk the map itself here.
        if (screens++ == 0) managed.keys.toList().forEach(::watch)
    }

    /** Its screen is gone, though it may still be under another one. */
    fun screenLeft() {
        if (--screens == 0) watched.toList().forEach(::unwatch)
    }

    private fun watch(id: String) {
        if (id in managed && watched.add(id)) prompts?.watch(id)
    }

    private fun unwatch(id: String) {
        if (watched.remove(id)) prompts?.unwatch(id)
    }

    /** Follow the prompts of the sessions this board looks after: those of its own profile, as the server takes it. */
    private fun followManaged(): List<FleetSession> {
        val store = prompts ?: return emptyList()
        val own = session ?: return emptyList()
        val ids = board?.manages.orEmpty().toSet()
        val rows = if (ids.isEmpty()) emptyList() else repo.state.value.snapshot?.let(::listed).orEmpty().filter { s ->
            boardKey(s) != key && s.profile == own.profile && (s.sessionId in ids || s.otherIds.any { it in ids })
        }
        val now = rows.mapTo(HashSet()) { it.sessionId }
        for (id in managed.keys - now) {
            managed.remove(id)?.cancel()
            unwatch(id)
        }
        for (id in now - managed.keys) {
            // In the map before it runs: its first word comes at once, and brings us here again.
            val follows = viewModelScope.launch(start = CoroutineStart.LAZY) { store.of(id).collect { refresh() } }
            managed.put(id, follows)?.cancel()
            if (screens > 0) watch(id)
            follows.start()
        }
        return rows
    }

    private fun standing(rows: List<FleetSession>): List<BoardItem> = rows.mapNotNull { s ->
        val p = prompts?.of(s.sessionId)?.value?.takeIf { it.any } ?: return@mapNotNull null
        val first = p.first
        val over = if (first != null) first.step == PromptStep.Over else !p.stands
        // Its name alone: what it wants to do is never part of anything that is kept.
        BoardItem("prompt:${s.sessionId}", s.name, if (over) Stand.PromptOver else Stand.Prompt, prompt = PromptAt(s, p))
    }.sortedBy { it.prompt?.prompts?.first?.prompt?.askedAt ?: Long.MAX_VALUE }

    /** Ask for the list again now. */
    fun reload() = reader.reload(key)

    /** A newer list ([next]) is there: the question shown stays where it can. */
    private fun onBoard(next: Board) {
        val shown = _ui.value.current
        val order = _ui.value.items
        val first = board == null
        board = next
        if (first) return
        val gone = shown?.takeIf { it.stand == Stand.Asks && (it.answer == null || it.answer.step == AnswerStep.Failed) && next.questions.none { q -> q.id == it.id } && !next.mayHide(it.id) }
        val now = items()
        // The one shown went: its words when some were typed, else the next one in line (not the first).
        val left = shown?.takeIf { now.none { i -> i.id == it.id } }?.let { s -> now.firstOrNull { it.unsent?.question == s.id } }
        // Asked again: it isn't gone after all.
        if (noticeOf?.let(next::open) != null) notice = null
        gone?.takeIf { left == null && answers.of(key).value.notices.none { n -> n.question == it.id } }?.let {
            noticeOf = it.id
            notice = "No longer asked: ${withoutMarks(it.asked)}"
        }
        if (shown != null && now.none { it.id == shown.id }) selected = left?.id ?: after(shown.id, order)
    }

    private fun items(): List<BoardItem> {
        // One with nothing but words typed before is no session that stands still: after those that wait.
        val (standing, words) = standing(followManaged()).partition { it.waits || it.prompt?.prompts?.first != null }
        val given: SessionAnswers = answers.of(key).value
        val questions = board?.questions.orEmpty()
        val reads = readsWhen(reader.live(key))
        val asks = mutableListOf<BoardItem>()
        val way = mutableListOf<BoardItem>()
        for (q in questions) if (q.open) {
            val a = answers.given(key, board!!, q)
            val name = answers.nameOf(q, a)
            if (a?.underWay == true && !answers.asksAgain(key, a)) way += BoardItem(q.id, q.text, Stand.OnItsWay, q, a, reads = reads, asker = name) else asks += BoardItem(q.id, q.text, Stand.Asks, q, a, asker = name)
        }
        return standing + asks.sortedBy { !it.question!!.prepared } +
            words +
            // The same words may have been typed for two questions of one id.
            given.unsent.map { BoardItem("unsent:${it.question}:${it.asked}:${it.words}", it.asked, Stand.Unsent, unsent = it) } +
            way +
            board?.let { answers.adrift(key, it) }.orEmpty().map { BoardItem("adrift:${it.to.answer}", it.to.asked, Stand.OnItsWay, answer = it, asker = answers.nameOf(null, it)) } +
            questions.filter { it.kept }.map { BoardItem(it.id, it.text, Stand.Kept, it, asker = answers.nameOf(it, null)) }
    }

    /** What to show once [id] needs nothing: the next that asks after it in [order], else the first. */
    private fun after(id: String, order: List<BoardItem>): String? {
        val asks = items().filter { it.waits && it.id != id }.map { it.id }
        val at = order.indexOfFirst { it.id == id }
        return order.drop(at + 1).firstOrNull { it.id in asks }?.id ?: asks.firstOrNull()
    }

    /** [own]: its owner asked for what shows now, so their next tap is meant for it. */
    private fun refresh(own: Boolean = false) {
        // With the old list, what the new one no longer asks would stand here as never answered.
        if (reader.turning(key)) return
        val reading = reader.reading(key).value
        reading.board?.takeIf { it !== board }?.let(::onBoard)
        val items = items()
        // The session shown goes on: the next in line, not the first.
        val was = _ui.value.current?.takeIf { it.id == selected && it.stand == Stand.Prompt }
        val still = items.firstOrNull { it.id == selected }?.let { was == null || it.waits || it.prompt?.prompts?.first != null } == true
        if (board != null && selected?.startsWith("prompt:") == true && !still) selected = after(selected.orEmpty(), _ui.value.items)
        val current = items.firstOrNull { it.id == selected }
            ?: items.firstOrNull { it.waits }
            ?: items.firstOrNull { it.stand == Stand.Unsent || it.stand == Stand.PromptOver }
        // Until the list is there, the one to show is only remembered.
        // Nor does it stay on one that wasn't picked while a prompt isn't read yet: that may be older.
        val unread = selected == null && items.any { i -> i.stand == Stand.Prompt && i.prompt?.prompts?.let { it.here && !it.failed && it.first == null } == true }
        if (board != null && !unread) selected = current?.id
        val shows = current?.let { listOf(it.id, it.asked, it.question?.at, it.question?.look, it.prompt?.prompts?.first?.digest) }
        if (own) changed = null else if (shows != showing && shows != null) changed = ticks()
        showing = shows
        askLater(items)
        val open = current?.question?.takeIf { current.stand == Stand.Asks }
        open?.let { answers.look(key, it) }
        keepFinished(open)
        val said = open?.let { answers.said(key, it) }
        val info = boardOf(session)
        val snap = repo.state.value.snapshot
        val link = repo.state.value.link
        val away = offlineMark(snap, follower.id) != null
        _ui.value = BoardUi(
            info = info,
            name = board?.title?.ifBlank { null } ?: info?.title?.ifBlank { null } ?: session?.name.orEmpty(),
            loaded = board != null,
            items = items,
            current = current,
            at = reading.at,
            error = reading.error,
            // Connecting is not offline: an answer waits its 5 seconds first.
            offline = link is Link.Reconnecting || link is Link.Failed || (away && said == null && finished?.gone != false && current?.question?.let { answers.straight(key, it) } != true),
            away = away,
            notice = answers.of(key).value.notices.firstOrNull()?.let(::noticeLine) ?: notice,
            unread = board?.unread?.size ?: 0,
            sessions = snap?.let(::listed).orEmpty().mapTo(HashSet()) { it.sessionId },
            asker = current?.question?.from?.session?.takeIf { it.isNotBlank() }?.let { id -> snap?.let(::listed).orEmpty().let { all -> all.firstOrNull { it.sessionId == id } ?: all.firstOrNull { it.jobId == id || id in it.otherIds } } },
            machine = session?.machine.orEmpty(),
            taken = snap?.let(::listed).orEmpty().filter { it.sessionId in managed }
                .mapNotNull { s -> prompts?.of(s.sessionId)?.value?.takeIf { it.taken != null }?.let { PromptAt(s, it) } }.maxByOrNull { it.prompts.taken!!.at },
            said = said,
            finished = finished,
            finishing = tap != null,
        )
        tap?.takeIf { open != null && !answers.reading(key, open) }?.let {
            tap = null
            give(open!!, it.option, it.words, wait = false)
        }
    }

    /** What they see finished stays as it is while [open], the question shown, is the one it answers. */
    private fun keepFinished(open: BoardQuestion?) {
        finished = finished?.let { f ->
            f.takeIf { open != null && board?.find(f.answer)?.id == open.id && board?.asks(f.answer) == true }?.copy(gone = f.gone || answers.gone(f.answer))
        }
        tap = tap?.takeIf { it.q.id == open?.id && it.q == open }
    }

    /** Look again when the session has had an answer for so long that its owner is asked again. */
    private fun askLater(items: List<BoardItem>) {
        later?.cancel()
        val wait = items.filter { it.stand == Stand.OnItsWay }.mapNotNull { i -> i.answer?.let { answers.asksAgainIn(key, it) } }.minOrNull() ?: return
        later = viewModelScope.launch {
            delay(wait)
            refresh()
        }
    }

    /** Show [id], the item this screen showed when the app was stopped; only once, for a screen made anew. */
    fun restore(id: String?) {
        if (restored) return
        restored = true
        if (id != null) select(id)
    }

    /** Show the item [id]; null for whatever needs its owner first. */
    fun select(id: String?) {
        selected = id
        refresh(own = true)
    }

    /** What stood over the question shown went (the session's own question, say): taps were meant for that until now. */
    fun uncovered() {
        changed = ticks()
    }

    /** One item on or back ([by] 1 or -1). */
    fun step(by: Int) {
        val items = _ui.value.items
        val at = items.indexOfFirst { it.id == selected }
        items.getOrNull(at + by)?.let { select(it.id) }
    }

    /** Answer [q] with [option]; false when that wasn't taken ([answered]), or not yet ([BoardUi.finished], [BoardUi.finishing]). */
    fun pick(q: BoardQuestion, option: BoardOption): Boolean = !blocked() && give(q, option, null)

    fun say(q: BoardQuestion, words: String): Boolean {
        if (words.isBlank() || blocked()) return false
        // What they typed is there again when they go back.
        answers.type(key, q, words)
        return give(q, null, words)
    }

    /** Nothing can go now, or the question came under their finger this very moment. */
    private fun blocked(): Boolean = _ui.value.offline || changed?.let { ticks() - it < SETTLE_MS } == true

    /** What answers a session's text is shown finished first, and only [send] gives it. */
    private fun give(q: BoardQuestion, option: BoardOption?, words: String?, wait: Boolean = true): Boolean {
        if (wait && answers.look(key, q, now = true) && answers.reading(key, q)) {
            tap = Tap(q, option, words)
            refresh()
            return false
        }
        answers.finish(key, q, option, words)?.let {
            finished = it
            finishedAt = ticks()
            refresh()
            return false
        }
        // The board's own machine is away: only what goes past it can go.
        if (_ui.value.away && !answers.straight(key, q)) return false
        return answered(q.id) { if (option != null) answers.pick(key, q, option) else answers.say(key, q, words.orEmpty()) }
    }

    /** Send what is shown [BoardUi.finished]; false when it can't go (any more), or came up this very moment. */
    fun send(): Boolean {
        refresh()
        val f = finished?.takeIf { !it.gone && ticks() - finishedAt >= SETTLE_MS && !blocked() } ?: return false
        return answered(f.answer.question) {
            answers.send(key, f).also { finished = null }
        }
    }

    /** Back from what is shown finished to its question: nothing goes. */
    fun back() {
        finished = null
        tap = null
        refresh(own = true)
    }

    /**
     * The next question shows at once, while this answer can still be taken back. False when it
     * wasn't taken: nothing can go now, it can't be kept, it is answered already, or the question
     * came under their finger this very moment.
     */
    private fun answered(question: String, give: () -> Boolean): Boolean {
        if (blocked()) return false
        val order = _ui.value.items
        notice = null
        val taken = give()
        if (taken) selected = after(question, order)
        refresh()
        return taken
    }

    /** Take back the answer to [question], which waits on this phone for the others of its dialog. */
    fun takeBack(question: String) {
        if (answers.takeBack(key, question)) select(question)
    }

    /** Its owner has seen that item [id] may have arrived, and that nobody can say. */
    fun forget(id: String) {
        _ui.value.items.firstOrNull { it.id == id }?.answer?.let { answers.forget(key, it.to.answer) }
        refresh()
    }

    /** Take back the answer that has not gone yet, and show its question. */
    fun undo() {
        answers.undo(key)?.let(::select)
    }

    /** The questions are left (another screen, the chat, the app): what was answered goes now. */
    fun leave() = answers.sendNow(key)

    /** Send the answer to [question] again; words changed since are what goes. */
    fun again(question: String): Boolean {
        val item = _ui.value.items.firstOrNull { it.id == question }
        val q = item?.question ?: return false
        val typed = words(q).trim()
        val said = item.answer?.to?.words
        // It surely isn't there, and what it answered may be over: they see what goes now.
        if (item.stand == Stand.Asks && item.answer?.step == AnswerStep.Failed && !item.answer.maybe && answers.look(key, q)) {
            val option = item.answer.to.option
            if (option == null) return say(q, typed.ifEmpty { said.orEmpty() })
            q.options.firstOrNull { it.label == option }?.let { return pick(q, it) }
        }
        return if (item.stand == Stand.Asks && said != null && typed.isNotEmpty() && typed != said) say(q, typed)
        else answered(question) { answers.again(key, q) }
    }

    fun words(q: BoardQuestion): String = answers.words(key, q)

    fun type(q: BoardQuestion, words: String) = answers.type(key, q, words)

    fun discard(unsent: Unsent) {
        answers.discard(key, unsent)
    }

    /** What [BoardUi.notice] says was seen. */
    fun noticed() {
        answers.of(key).value.notices.firstOrNull()?.let { answers.seen(key, it) } ?: run { notice = null }
        refresh()
    }

    fun picture(q: BoardQuestion, p: BoardPicture): StateFlow<PictureState> = pictures.of(key(q, p), source())

    fun retryPicture(q: BoardQuestion, p: BoardPicture) = key(q, p).let { k -> pictures.retry(source()) { it == k } }

    private fun source() = PictureSource(session?.machine.orEmpty(), follower.id)

    private fun key(q: BoardQuestion, p: BoardPicture) = PictureKey(key, p.path, "${q.id}@${q.at}:${q.text}")

    companion object {
        /** So long after a question came to stand there by itself, a tap was still meant for what stood there before. */
        const val SETTLE_MS = 500L
    }
}
