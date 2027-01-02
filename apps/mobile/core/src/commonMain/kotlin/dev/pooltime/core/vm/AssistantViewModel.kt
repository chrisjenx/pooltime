package dev.pooltime.core.vm

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.pooltime.core.board.AnswerStep
import dev.pooltime.core.board.BoardAnswer
import dev.pooltime.core.board.BoardOption
import dev.pooltime.core.board.BoardPicture
import dev.pooltime.core.board.BoardPictures
import dev.pooltime.core.board.BoardQuestion
import dev.pooltime.core.board.PictureKey
import dev.pooltime.core.board.PictureSource
import dev.pooltime.core.board.PictureState
import dev.pooltime.core.lists.Assistant
import dev.pooltime.core.lists.Given
import dev.pooltime.core.lists.GivenStep
import dev.pooltime.core.lists.ListAnswers
import dev.pooltime.core.lists.ListQuestion
import dev.pooltime.core.lists.Lists
import dev.pooltime.core.lists.Told
import dev.pooltime.core.lists.turnBox
import dev.pooltime.core.lists.held
import dev.pooltime.core.lists.Turns
import dev.pooltime.core.lists.TurnBox
import dev.pooltime.core.lists.Turn
import dev.pooltime.core.lists.Running
import dev.pooltime.core.lists.assistants
import dev.pooltime.core.lists.questions
import dev.pooltime.core.markdown.withoutMarks
import dev.pooltime.core.outbox.BoardRef
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.ProfileFilterStore
import dev.pooltime.core.repo.SessionsState
import dev.pooltime.core.sessions.effectiveFilter
import dev.pooltime.core.sessions.profileCounts
import dev.pooltime.core.needs.Need
import dev.pooltime.core.needs.NeedAnswer
import dev.pooltime.core.needs.NeedAnswers
import dev.pooltime.core.needs.NeedRead
import dev.pooltime.core.needs.NeedShown
import dev.pooltime.core.needs.itemOf
import dev.pooltime.core.needs.needOf
import dev.pooltime.core.needs.opens
import dev.pooltime.core.needs.readNeed
import dev.pooltime.core.needs.to
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.notify.waitsFor
import dev.pooltime.core.board.Asker
import dev.pooltime.core.outbox.DialogAnswer
import dev.pooltime.core.prompt.PromptStep
import dev.pooltime.core.prompt.Prompts
import dev.pooltime.core.proto.Peek
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.merge
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.launch
import kotlin.time.TimeSource

data class AssistantUi(
    /** The one whose page shows, or whose question is open; null until the lists are read. */
    val shown: Assistant? = null,
    /** What all assistants ask, the oldest first, as the screen shows questions anywhere; [BoardUi.current] is the open one. */
    val board: BoardUi = BoardUi(),
    /** Those of them that are [shown]'s own and wait; what its sessions wait with is in [others]. */
    val own: List<BoardItem> = emptyList(),
    /** The sessions it looks after that wait for something only their owner can settle, the longest first: each is answered in its session. */
    val others: List<FleetSession> = emptyList(),
    /** When the lists were read (Unix ms), while the newest can't be had. */
    val old: Long? = null,
    /** Nothing can be sent now: it waits on this phone. */
    val offline: Boolean = false,
    /** Said to [shown] and not there yet, or refused. */
    val told: List<Told> = emptyList(),
    /** What it was told last from this screen, once it has that. */
    val sent: String? = null,
    /** Counts the times that words were put in the field for [shown] from somewhere else. */
    val put: Int = 0,
    /** What the menu offers of [shown]: pause, resume, turn off. */
    val turnBox: TurnBox? = null,
    /** Which of [others] open on this screen, by session: as which item of [board]. */
    val opens: Map<String, String> = emptyMap(),
) {
    /** A question is open. */
    val asking: Boolean get() = board.current != null
}

/**
 * The assistant of session [first] with what was asked of it and how far it is, and what all
 * assistants ask, one question after the other. [answering]: only the questions, from the oldest
 * on; then it is [done] with the last one.
 *
 * On the main thread, as [Lists] and [ListAnswers].
 */
class AssistantViewModel(
    private val first: String,
    val answering: Boolean,
    private val fleet: StateFlow<SessionsState>,
    private val lists: Lists,
    private val answers: ListAnswers,
    private val pictures: BoardPictures,
    private val profiles: ProfileFilterStore,
    private val turns: Turns,
    private val needs: NeedAnswers,
    private val prompts: Prompts?,
    private val api: suspend () -> FleetApi?,
    /** Counts ms, whatever the wall clock does. */
    private val ticks: () -> Long = TimeSource.Monotonic.markNow().let { { it.elapsedNow().inWholeMilliseconds } },
) : ViewModel() {
    private val _ui = MutableStateFlow(AssistantUi())
    val ui: StateFlow<AssistantUi> = _ui.asStateFlow()

    private val ended = Channel<Unit>(Channel.CONFLATED)

    /** The last question was answered, and only those were to be shown. */
    val done: Flow<Unit> = ended.receiveAsFlow()

    /** The list whose page it is. */
    private var page: String? = null
    /** [page]'s assistant was turned off. */
    private var over = false

    /** The open question: `shop/Q7`. */
    private var open: String? = null
    private var began = false
    private var notice: String? = null
    private var put = 0

    /** Its owner is in the chat, or writes to the assistant: no other one takes its place by itself. */
    private var staying = false

    /** What is open, and when ([ticks]) it came there without its owner's doing. */
    private var showing: List<Any?>? = null
    private var changed: Long? = null

    /** What was on its way to an assistant. */
    private var onWay = emptyList<Told>()
    private var sent: Told? = null

    /** What was read of a session's wait, and its row as it was then. */
    private class Reading(var row: List<Any?>, var read: NeedRead? = null, var job: Job? = null)

    private val reads = HashMap<String, Reading>()

    /** The sessions whose permission prompts are followed. */
    private val followed = HashMap<String, Job>()
    private var watching = false

    private val live: Boolean get() = fleet.value.link == Link.Live

    init {
        refresh()
        viewModelScope.launch { merge(answers.state, lists.state, fleet, turns.state, needs.state).collect { refresh() } }
    }

    /** The screen is there: the lists are asked for often until [left]. */
    fun shown() {
        lists.watch(list = true)
        if (!watching) followed.keys.forEach { prompts?.watch(it) }
        watching = true
    }

    fun left() {
        lists.unwatch(list = true)
        if (watching) followed.keys.forEach { prompts?.unwatch(it) }
        watching = false
    }

    private fun all(): List<Assistant> {
        // Until the sessions are there nobody knows which profiles there are: then the picked one counts.
        val filter = fleet.value.snapshot?.let { effectiveFilter(profiles.current(), profileCounts(it)) } ?: profiles.current()
        // From what is known this moment: [dev.pooltime.core.lists.Assistants] may come after the lists.
        return assistants(held(lists.state.value.lists, turns.state.value.going), answers.state.value, fleet.value.snapshot).filter { it.list.id == page || it.goesBy(first) || filter.matches(it.list.profile) }
    }

    private fun items(all: List<Assistant>): List<BoardItem> {
        val asks = mutableListOf<BoardItem>()
        val way = mutableListOf<BoardItem>()
        for (a in all) for (q in a.list.questions) {
            val given = answers.state.value.of(a.list.id, q.question.id)
            val item = item(a, q, given)
            if (item.stand == Stand.Asks) asks += item else way += item
        }
        for (a in all) for ((s, need) in opening(a)) {
            val item = item(a, s, need) ?: continue
            if (item.waits) asks += item else way += item
        }
        return asks.sortedBy { it.question?.at ?: it.prompt?.prompts?.first?.prompt?.askedAt ?: Long.MAX_VALUE } + way
    }

    /** The sessions of [a] whose wait is answered here, each with which wait that is. */
    private fun opening(a: Assistant): List<Pair<FleetSession, Need>> {
        val snap = fleet.value.snapshot ?: return emptyList()
        return a.others.mapNotNull { s -> needOf(s)?.takeIf { opens(snap, s, it) }?.let { s to it } }
    }

    private fun given(s: FleetSession, need: Need): NeedAnswer? = needs.state.value.to(s, need)

    private fun item(a: Assistant, s: FleetSession, need: Need): BoardItem? {
        if (need == Need.Prompt) {
            val p = prompts?.of(s.sessionId)?.value?.takeIf { it.any } ?: return null
            val stand = if (p.first?.step == PromptStep.Over) Stand.PromptOver else Stand.Prompt
            return BoardItem("${a.list.id}/prompt:${s.sessionId}", s.name, stand, prompt = PromptAt(s, p), of = a.list.title)
        }
        val key = itemOf(s, need)
        val id = "${a.list.id}/$key"
        val read = reads[id]?.read
        val g = given(s, need)
        val later = if (live) null else "once this phone is connected again"
        val (step, why) = when (g?.step) {
            null, GivenStep.Holding -> AnswerStep.Holding to later
            GivenStep.Going -> (if (live) AnswerStep.Sending else AnswerStep.Waiting) to later
            GivenStep.There -> AnswerStep.Sent to null
            GivenStep.Failed -> AnswerStep.Failed to g.why
        }
        val question = BoardQuestion(
            id = key,
            text = read?.title ?: waitsFor(s),
            at = s.alertsWith?.since,
            from = Asker(s.name, s.sessionId),
            options = read?.options.orEmpty().mapIndexed { i, o -> BoardOption(withoutMarks(o), number = i + 1) },
            pictures = read?.pictures.orEmpty().map { BoardPicture(it.path, it.caption) },
        )
        return BoardItem(
            id = id,
            asked = question.text,
            stand = if (g == null || g.step == GivenStep.Failed) Stand.Asks else Stand.OnItsWay,
            question = question,
            answer = g?.let {
                val to = BoardRef(a.list.id, key, key, it.title, option = it.label.takeIf { _ -> it.words == null }, words = it.words, send = it.label)
                BoardAnswer(to, step, it.goes, why)
            },
            asker = s.name,
            of = a.list.title,
            holds = NeedAnswers.HOLD_MS,
            need = NeedShown(s.sessionId, s.name, need, read),
        )
    }

    /** Read the open wait from its machine, and again when its row says that the session did something. */
    private fun read(item: BoardItem) {
        val shown = item.need ?: return
        val s = session(shown.session) ?: return
        val row = listOf(given(s, shown.need)?.why, s.needs, s.detail, s.activity?.kind, s.needsYou, s.plan, s.dialog, s.offlineSince, s.moving, s.status, s.state)
        val r = reads.getOrPut(item.id) { Reading(emptyList()) }
        if (r.row == row || r.job?.isActive == true) return
        r.row = row
        r.job = viewModelScope.launch {
            val peek = try {
                // One that is away says so without being asked.
                if (s.offlineSince != null) Peek() else api()?.peek(s.sessionId)
            } catch (e: CancellationException) {
                throw e
            } catch (_: Exception) {
                null
            }
            r.read = if (peek != null) readNeed(s, shown.need, peek)
            else NeedRead(shown.need, waitsFor(s), shut = "It can't be read now. Open it again to try once more.")
            r.job = null
            // A refusal of another question than this one isn't this one's: it is said, and nothing of it stays here.
            val read = r.read
            given(s, shown.need)?.takeIf { it.step == GivenStep.Failed && read != null && read.shut == null && otherThan(it, read) }?.let {
                lost(it)
                needs.drop(it)
            }
            refresh()
        }
    }

    private fun otherThan(a: NeedAnswer, read: NeedRead): Boolean = when (a.need) {
        Need.Text -> read.last != (a.after?.id ?: a.last)
        is Need.Dialog -> read.shown != a.shown
        else -> false
    }

    /** The prompts of the sessions that stand at one are followed while this screen is there. */
    private fun follow(all: List<Assistant>) {
        val store = prompts ?: return
        val now = all.flatMap { opening(it) }.filter { it.second == Need.Prompt }.mapTo(HashSet()) { it.first.sessionId }
        for (id in followed.keys - now) {
            followed.remove(id)?.cancel()
            if (watching) store.unwatch(id)
        }
        for (id in now - followed.keys) {
            val job = viewModelScope.launch(start = CoroutineStart.LAZY) { store.of(id).collect { refresh() } }
            followed[id] = job
            if (watching) store.watch(id)
            job.start()
        }
    }

    /** What is over of the answers given to sessions. */
    private fun settle() {
        val snap = fleet.value.snapshot ?: return
        fun stands(a: NeedAnswer) = snap.sessions.firstOrNull { it.sessionId == a.session }?.let { s -> s.alertsWith?.waits == true && s.alertsWith.since == a.since && needOf(s) == a.need } == true
        // One that was refused and is asked no longer has no question to stand under: it is said here, once.
        needs.state.value.filter { it.step == GivenStep.Failed && !stands(it) }.forEach(::lost)
        needs.settle(::stands)
    }

    private fun lost(a: NeedAnswer) {
        val how = if (a.tried == null) "Not sent" else "Not confirmed"
        notice = "$how: “${a.label}” to ${a.name.ifEmpty { "its session" }}, ${a.why}"
        if (keep(a.list, a.item)) notice += ". What you typed is in the field for the assistant."
    }

    /** Words typed for [item], which is asked no longer, move to the field for its assistant. */
    private fun keep(list: String, item: String): Boolean {
        val typed = answers.typed(list, item)
        if (typed.isBlank()) return false
        answers.type(list, item, "")
        answers.type(list, "", sequenceOf(answers.typed(list), typed).filter { it.isNotBlank() }.joinToString("\n"))
        put++
        return true
    }

    private fun item(a: Assistant, q: ListQuestion, g: Given?): BoardItem {
        val later = if (live) null else "once this phone is connected again"
        val (step, why) = when (g?.step) {
            null, GivenStep.Holding -> AnswerStep.Holding to later
            GivenStep.Going -> (if (live) AnswerStep.Sending else AnswerStep.Waiting) to later
            GivenStep.There -> AnswerStep.Sent to null
            GivenStep.Failed -> AnswerStep.Failed to g.why
        }
        return BoardItem(
            id = "${a.list.id}/${q.question.id}",
            asked = q.question.text,
            stand = if (g == null || g.step == GivenStep.Failed) Stand.Asks else Stand.OnItsWay,
            question = q.question,
            answer = g?.let {
                val to = BoardRef(a.list.id, it.question, it.question, it.asked, option = it.label.takeIf { _ -> it.words == null }, words = it.words, send = it.label)
                BoardAnswer(to, step, it.goes, why)
            },
            asker = q.question.from?.session?.let { session(it)?.name?.ifBlank { null } },
            of = a.list.title,
            holds = if (q.forGood) ListAnswers.HOLD_FOR_GOOD_MS else ListAnswers.HOLD_MS,
        )
    }

    private fun session(id: String): FleetSession? =
        fleet.value.snapshot?.let { it.sessions + it.offlineSessions }.orEmpty().let { all -> all.firstOrNull { it.sessionId == id } ?: all.firstOrNull { it.jobId == id || id in it.otherIds } }

    /** What to show once [id] needs nothing: the next that asks after it in [order], else the first. */
    private fun after(id: String, order: List<BoardItem>, now: List<BoardItem>): String? {
        val asks = now.filter { it.waits && it.id != id }.map { it.id }
        return order.drop(order.indexOfFirst { it.id == id } + 1).firstOrNull { it.id in asks }?.id ?: asks.firstOrNull()
    }

    /** [own]: its owner asked for what shows now, so their next tap is meant for it. */
    private fun refresh(own: Boolean = false) {
        settle()
        val read = lists.state.value
        val all = all()
        if (page == null) page = all.firstOrNull { it.goesBy(first) }?.list?.id
        // Turned off: there is no page of it any more.
        if (!answering && !over && read.loaded && page != null && held(read.lists, turns.state.value.going).none { it.id == page && (it.running == Running.On || it.running == Running.Paused) }) {
            over = true
            ended.trySend(Unit)
        }
        // It stays as it was while the screen goes.
        if (over) return
        follow(all)
        val items = items(all)
        if (answering && !began && read.loaded && fleet.value.snapshot != null) {
            began = true
            if (open == null) open = items.firstOrNull { it.waits }?.id
            if (open == null) ended.trySend(Unit)
        }
        val was = _ui.value.board
        // The open one went without an answer from here.
        open?.takeIf { id -> read.loaded && items.none { it.id == id } }?.let { id ->
            was.items.firstOrNull { it.id == id }?.takeIf { it.waits && !answeredHere(it) }?.let { gone(it) }
            if (staying) {
                page = id.substringBeforeLast('/')
                open = null
            } else go(after(id, was.items, items))
        }
        // Done: it stays as it was while the screen goes.
        if (answering && began && open == null && !staying) return
        val current = items.firstOrNull { it.id == open }
        current?.let(::read)
        val shows = current?.let { listOf(it.id, it.asked, it.question) }
        if (own) changed = null else if (shows != showing && shows != null) changed = ticks()
        showing = shows
        val shown = all.firstOrNull { it.list.id == (current?.id?.substringBeforeLast('/') ?: page) } ?: if (answering) all.firstOrNull() else null
        val told = answers.state.value.told
        // What is no longer on its way, and wasn't refused, is there.
        onWay.lastOrNull { o -> o.why == null && told.none { it.id == o.id } }?.let { sent = it }
        onWay = told
        val error = read.error != null && (read.old.isEmpty() || shown?.list?.id in read.old)
        _ui.value = AssistantUi(
            shown = shown,
            board = BoardUi(
                name = shown?.list?.title.orEmpty(),
                loaded = read.loaded,
                items = items,
                current = current,
                at = read.at,
                notice = notice,
                unread = shown?.list?.unread ?: 0,
                sessions = fleet.value.snapshot?.let { it.sessions + it.offlineSessions }.orEmpty().mapTo(HashSet()) { it.sessionId },
                asker = current?.question?.from?.session?.let(::session),
            ),
            own = items.filter { it.waits && it.need == null && it.prompt == null && it.id.substringBeforeLast('/') == shown?.list?.id },
            // One that was answered here waits no longer for its owner.
            others = shown?.others.orEmpty().filter { s -> needOf(s)?.let { given(s, it) }?.let { it.step != GivenStep.Failed } != true },
            opens = items.filter { it.waits && it.id.substringBeforeLast('/') == shown?.list?.id }.mapNotNull { i -> (i.need?.session ?: i.prompt?.session?.sessionId)?.let { it to i.id } }.toMap(),
            old = read.at.takeIf { !live || error },
            offline = fleet.value.link.let { it is Link.Reconnecting || it is Link.Failed },
            told = told.filter { it.list == shown?.list?.id },
            sent = sent?.takeIf { it.list == shown?.list?.id }?.text,
            put = put,
            turnBox = shown?.list?.let { turnBox(it, fleet.value.snapshot, turns.state.value.going[it.id]) },
        )
    }

    /** A prompt that left because it was allowed or denied from this phone. */
    private fun answeredHere(item: BoardItem): Boolean {
        val p = item.prompt ?: return false
        val first = p.prompts.first ?: return false
        return first.step == PromptStep.Sending || prompts?.of(p.session.sessionId)?.value?.taken?.id == first.prompt.id
    }

    /** [item] is no longer asked: what was typed for it isn't lost. */
    private fun gone(item: BoardItem) {
        val (list, q) = item.id.substringBeforeLast('/') to item.id.substringAfterLast('/')
        // A refusal says more than this, and has moved the words already.
        if (item.need != null && answers.typed(list, q).isBlank() && notice?.startsWith("Not ") == true) return
        notice = "No longer asked: ${withoutMarks(item.asked)}"
        if (keep(list, q)) notice += ". What you typed is in the field for ${item.of}."
    }

    /** Open [next], or be done. */
    private fun go(next: String?) {
        open = next
        if (next == null && answering) ended.trySend(Unit)
    }

    /** Open question [id]; null for the page. [own]: not by itself, so their next tap is meant for it. */
    fun select(id: String?, own: Boolean = true) {
        // Opened anew, it is read anew.
        if (id != open) reads[id]?.row = emptyList()
        open = id
        refresh(own)
    }

    /** See [staying]; after it the questions go on. */
    fun stay(on: Boolean) {
        staying = on
        if (on || !answering || !began || open != null) return
        go(items(all()).firstOrNull { it.waits }?.id)
        refresh()
    }

    /** One question on or back ([by] 1 or -1). */
    fun step(by: Int) {
        val items = _ui.value.board.items
        items.getOrNull(items.indexOfFirst { it.id == open } + by)?.let { select(it.id) }
    }

    fun pick(option: BoardOption): Boolean =
        if (_ui.value.board.current?.need != null) giveNeed { s, list, read, id -> needs.give(s, list, read, picked = read.options.getOrNull(option.number - 1) ?: return@giveNeed false, item = id) }
        else give { list, q -> answers.pick(list, q, option.number) }

    fun say(words: String): Boolean = if (_ui.value.board.current?.need != null) {
        giveNeed { s, list, read, id ->
            answers.type(list, id, words)
            needs.give(s, list, read, words = words, item = id)
        }
    } else give { list, q ->
        answers.type(list, q.question.id, words)
        answers.say(list, q, words)
    }

    /** The answers of the open dialog's card. */
    fun answerDialog(text: String, answered: List<DialogAnswer>): Boolean = giveNeed { s, list, read, id -> needs.giveDialog(s, list, read, text, answered, id) }

    /** Answers the open wait of a session; the next one shows at once. False when it wasn't taken. */
    private fun giveNeed(how: (FleetSession, String, NeedRead, String) -> Boolean): Boolean {
        if (changed?.let { ticks() - it < BoardViewModel.SETTLE_MS } == true) return false
        val id = open ?: return false
        val order = _ui.value.board.items
        val was = _ui.value.board.current ?: return false
        // Just what is on screen: the session may have gone on this moment.
        val now = items(all()).firstOrNull { it.id == id }?.takeIf { it.question == was.question && it.need == was.need } ?: return false
        val read = now.need?.read ?: return false
        val s = session(now.need.session) ?: return false
        notice = null
        // One can be taken back at a time.
        answers.sendNow()
        if (!how(s, id.substringBeforeLast('/'), read, id.substringAfterLast('/'))) return false
        go(after(id, order, items(all())))
        refresh()
        return true
    }

    /** Send the answer to the open question that was refused again; words changed since are what goes. */
    fun again(): Boolean {
        val item = _ui.value.board.current ?: return false
        val a = item.answer ?: return false
        val typed = typed().trim()
        // A dialog's card again, only onto just what it was filled in for.
        item.need?.takeIf { it.need is Need.Dialog }?.let { n ->
            val was = session(n.session)?.let { given(it, n.need) } ?: return false
            return was.shown == n.read?.shown && answerDialog(was.text, was.answers)
        }
        if (a.to.words != null || typed.isNotEmpty()) return say(typed.ifEmpty { a.to.words.orEmpty() })
        return item.question?.options?.firstOrNull { it.label == withoutMarks(a.to.option.orEmpty()) }?.let(::pick) == true
    }

    /** Answers the open question; the next one shows at once. False when it wasn't taken. */
    private fun give(how: (String, ListQuestion) -> Boolean): Boolean {
        // It came under their finger this very moment.
        if (changed?.let { ticks() - it < BoardViewModel.SETTLE_MS } == true) return false
        val id = open ?: return false
        val order = _ui.value.board.items
        val a = all().firstOrNull { it.list.id == id.substringBeforeLast('/') } ?: return false
        // Just what is on screen: a newer one may have come this moment.
        val q = a.list.question(id.substringAfterLast('/'))?.takeIf { it.question == _ui.value.board.current?.question } ?: return false
        notice = null
        needs.sendNow()
        // Not by what the answer tells at once: it is still the open one then.
        if (!how(a.list.id, q)) return false
        go(after(id, order, items(all())))
        refresh()
        return true
    }

    /** Take back the answer that has not gone yet, and show its question. */
    fun undo() {
        needs.undo()?.let { return select("${it.list}/${it.item}") }
        answers.undo()?.let { select("${it.list}/${it.question}") }
    }

    private fun typed(): String = open?.let { answers.typed(it.substringBeforeLast('/'), it.substringAfterLast('/')) }.orEmpty()

    /** Whose [q] is: another list may have one of the same number. */
    private fun ownerOf(q: BoardQuestion): String? = _ui.value.board.items.firstOrNull { it.question == q }?.id?.substringBeforeLast('/')

    fun words(q: BoardQuestion): String = ownerOf(q)?.let { answers.typed(it, q.id) }.orEmpty()

    /** [words] are typed for [q], which may not be the open one any more. */
    fun type(q: BoardQuestion, words: String) {
        ownerOf(q)?.let { answers.type(it, q.id, words) }
    }

    /** What is typed for the assistant of [list]. */
    fun message(list: String): String = answers.typed(list)

    fun typeMessage(list: String, words: String) = answers.type(list, "", words)

    /** Say it to the assistant of [list], perhaps [about] one of its requests. */
    fun tell(list: String, words: String, about: String?): Boolean {
        sent = null
        return answers.tell(list, words, about)
    }

    fun tellAgain(t: Told) = answers.tellAgain(t)

    /** Its words are in the field again. */
    fun untell(t: Told) {
        answers.untell(t)
        put++
        refresh()
    }

    /** Turn [list]'s assistant, which the menu was opened for. */
    fun turn(list: String, to: Turn): Boolean = _ui.value.turnBox?.takeIf { it.list == list }?.let { turns.turn(it, to) } == true

    fun noticed() {
        notice = null
        refresh()
    }

    fun picture(q: BoardQuestion, p: BoardPicture): StateFlow<PictureState> = key(q, p).let { (k, from) -> pictures.of(k, from) }

    fun retryPicture(q: BoardQuestion, p: BoardPicture) = key(q, p).let { (k, from) -> pictures.retry(from) { it == k } }

    /** The session that made the picture at [path], on whose machine it lies. */
    fun madeBy(q: BoardQuestion, path: String): FleetSession? = _ui.value.board.items.firstOrNull { it.question?.id == q.id && it.need != null }?.need?.let { session(it.session) } ?: _ui.value.shown.let { a -> a?.list?.question(q.id)?.picturesOf?.get(path)?.let(::session) ?: a?.session }

    private fun key(q: BoardQuestion, p: BoardPicture): Pair<PictureKey, PictureSource> {
        val a = _ui.value.shown
        val from = madeBy(q, p.path)
        return PictureKey("list:${a?.list?.id}", p.path, "${q.id}@${q.at}:${q.text}") to PictureSource(from?.machine.orEmpty(), from?.sessionId.orEmpty())
    }

    /** `Answer 3 questions`, for a screen without the questions. */
    companion object {
        fun answer(n: Int): String = "Answer ${questions(n)}"
    }
}
