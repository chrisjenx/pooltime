package dev.pooltime.core

import kotlinx.coroutines.flow.MutableStateFlow
import dev.pooltime.core.repo.SessionsState
import dev.pooltime.core.proto.NeedsYou
import dev.pooltime.core.lists.GivenStep
import dev.pooltime.core.needs.DONE
import dev.pooltime.core.needs.NeedRead
import dev.pooltime.core.needs.Need
import dev.pooltime.core.needs.NeedAnswers
import dev.pooltime.core.board.AnswerSender
import dev.pooltime.core.board.AnswerStep
import dev.pooltime.core.board.BoardAnswers
import dev.pooltime.core.board.BoardCache
import dev.pooltime.core.board.BoardInfo
import dev.pooltime.core.board.BoardPictures
import dev.pooltime.core.board.BoardReader
import dev.pooltime.core.board.Boards
import dev.pooltime.core.board.LastSaid
import dev.pooltime.core.board.PictureState
import dev.pooltime.core.board.hiddenLine
import dev.pooltime.core.board.standLine
import dev.pooltime.core.board.throughLine
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.outbox.OutState
import dev.pooltime.core.outbox.Outbox
import dev.pooltime.core.proto.Activity
import dev.pooltime.core.proto.ActivityKind
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.proto.With
import dev.pooltime.core.prompt.Prompts
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.ExtraTime
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.Presence
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryFileCache
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.vm.BoardViewModel
import dev.pooltime.core.vm.Stand
import androidx.lifecycle.ViewModelStore
import app.cash.sqldelight.db.QueryResult
import app.cash.sqldelight.db.SqlDriver
import app.cash.sqldelight.db.SqlPreparedStatement
import io.ktor.client.engine.mock.respond
import io.ktor.client.engine.mock.toByteArray
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpMethod
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import io.ktor.utils.io.ByteChannel
import io.ktor.utils.io.writeStringUtf8
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.Delay
import kotlinx.coroutines.InternalCoroutinesApi
import kotlinx.coroutines.Job
import kotlinx.coroutines.MainCoroutineDispatcher
import kotlinx.coroutines.Runnable
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import kotlin.coroutines.CoroutineContext
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/**
 * A session's questions and the answers given to them: fetched when the version changes, held for
 * 5 seconds, sent, and taken only when a newer board says so. Typed words are never lost on the way.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class BoardViewModelTest {
    private val creds = Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")

    @AfterTest
    fun tearDown() = Dispatchers.resetMain()

    private fun q(id: String, more: String = "") =
        """{"id":"$id","text":"$id?","at":100,"options":[{"label":"Yes","send":"$id: 1","pick":true},{"label":"No","send":"$id: 2"}],"own_words":"$id: "$more}"""

    private fun board(vararg questions: String) = """{"v":1,"title":"shop","questions":[${questions.joinToString(",")}]}"""

    /** A disk that can be full. */
    private class Disk(private val real: SqlDriver) : SqlDriver by real {
        var full = false
        override fun execute(identifier: Int?, sql: String, parameters: Int, binders: (SqlPreparedStatement.() -> Unit)?): QueryResult<Long> {
            if (full && !sql.startsWith("DELETE", ignoreCase = true)) throw IllegalStateException("database or disk is full")
            return real.execute(identifier, sql, parameters, binders)
        }
    }

    /** A server with a session `s1` that has a board, [file], and with [other] a second one, `s2`. A version is its file's, as the agent's. */
    private inner class Fleet(val scope: TestScope) {
        var file = board(q("Q1"), q("Q2"), q("Q3"))
        var other: String? = null
        var fileStatus = HttpStatusCode.OK
        var fetched = 0

        /** What came, in order: `file s1`, `s1 Q1: 1`. */
        val log = mutableListOf<String>()

        /** Other sessions that stand still at a permission prompt: its id, and each prompt with when it was asked. */
        var standing = emptyMap<String, List<Pair<String, Long>>>()
        var slow = ""
        var profileOf = emptyMap<String, String>()
        var otherIds = emptyMap<String, List<String>>()

        /** The id `s1` has now, and where it runs. */
        var id = "s1"
        var machine = "mini-1"
        var pictures = HttpStatusCode.OK

        /** The stream says something at once. */
        var connects = true
        val replies = mutableListOf<String>()
        val bodies = mutableListOf<String>()

        /** Session `a1` on `mini-2` asks what the board shows, in a dialog. Null: the fleet has no such session. */
        var askerProfile: String? = null
        var askers = false
        var straight = true
        var askerOnline = true
        var notAsShown = false

        /** Its dialog is over. */
        var movedOn = false

        /** What it asked had another answer. */
        var answeredFirst = false
        var askerName = "Shop: cards"
        var askerNote: String? = null

        /** What `a1` said last, its id and its text; null: its machine can't tell. */
        var last: Pair<String, String>? = null
        var after = true
        var peeks = 0
        var peekFails = false
        var peekTakes = 0L
        var askerWorks = false
        var askerHook: String? = null
        var askerNeeds: String? = null
        var askerRefuses: (suspend () -> Nothing)? = null
        var profile: String? = null
        var refuse: (suspend () -> Nothing)? = null
        var replyStatus = HttpStatusCode.OK
        var replyBody = """{"machine":"mini-1","result":{"ok":true}}"""
        private var stream: ByteChannel? = null
        private val json = headersOf(HttpHeaders.ContentType, "application/json")
        private val engine = testEngine(scope.testScheduler) { req ->
            val path = req.url.encodedPath
            when {
                path.endsWith("/prompt") && req.method == HttpMethod.Get -> path.substringAfter("/sessions/").substringBefore('/').let { id ->
                    if (id == slow) delay(300)
                    respond("""{"prompts":[${standing[id].orEmpty().joinToString(",") { (p, at) -> """{"id":"$p","digest":"$p","tool":"Bash","allowable":true,"asked_at":$at}""" }}]}""", HttpStatusCode.OK, json)
                }
                path.endsWith("/prompt") -> {
                    log += "${path.substringAfter("/sessions/").substringBefore('/')} ${req.body.toByteArray().decodeToString()}"
                    respond("""{"ok":true}""", HttpStatusCode.OK, json)
                }
                path.endsWith("/events") -> respond(ByteChannel().also { stream = it; if (connects) it.event(snapshot()) }, HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "text/event-stream"))
                "/files/" in path -> {
                    val name = req.url.parameters["path"].orEmpty()
                    val status = if (name.endsWith(".json")) fileStatus else pictures
                    fetched++
                    log += "file ${req.url.parameters["session"]}" + if (name.endsWith(".json")) "" else " ${path.substringAfterLast('/')}"
                    respond(if (status != HttpStatusCode.OK) """{"error":"no such file"}""" else if ("/j2/" in name) other!! else file, status, json)
                }
                path.endsWith("/peek") -> {
                    peeks++
                    delay(peekTakes)
                    if (peekFails) error("cut off")
                    val said = last?.let { (id, text) -> """"last":{"id":"$id","text":${kotlinx.serialization.json.JsonPrimitive(text)}}""" }.orEmpty()
                    respond("""{"machine":"mini-2","result":{"ok":true,"peek":{$said}}}""", HttpStatusCode.OK, json)
                }
                req.method == HttpMethod.Post -> {
                    val body = req.body.toByteArray().decodeToString()
                    val text = FleetJson.parseToJsonElement(body).jsonObject.getValue("text").jsonPrimitive.content
                    bodies += body
                    val asker = "/sessions/a1/" in path
                    replies += text
                    log += "${path.substringAfter("/sessions/").substringBefore('/')} $text"
                    if (asker) askerRefuses?.invoke() else refuse?.invoke()
                    if (asker && movedOn) respond("""{"error":"it moved on","code":"moved_on"}""", HttpStatusCode.Conflict, json)
                    else if (asker && answeredFirst) respond("""{"error":"it had another answer","code":"answered_first"}""", HttpStatusCode.Conflict, json)
                    else if (asker && askerNote != null) respond("""{"machine":"mini-2","result":{"ok":true,"error":"$askerNote"}}""", HttpStatusCode.OK, json)
                    else if (asker && notAsShown) respond("""{"error":"it asks something else","code":"not_as_shown"}""", HttpStatusCode.Conflict, json)
                    else respond(if (asker) """{"machine":"mini-2","result":{"ok":true}}""" else replyBody, if (asker) HttpStatusCode.OK else replyStatus, json)
                }
                else -> error(path)
            }
        }
        private val conn = ConnectionRepository(CredentialStore(MemoryStore()).apply { save(creds) }) { s, _, t -> FleetApi(engine, s, t) }
        val files = MemoryFileCache()

        /** What runs until the app is stopped. */
        private fun running() = CoroutineScope(scope.backgroundScope.coroutineContext + Job(scope.backgroundScope.coroutineContext[Job]))
        private var app = running()
        val driver = Disk(testDriver())

        /** So far the phone's clock is ahead of the machines'. */
        var ahead = 0L
        private val ticksOn = { scope.testScheduler.currentTime }
        val clock = { ticksOn() + ahead }

        /** Off: its owner takes their time between two taps, though the test's clock stands still. */
        var hurried = false
        private var taps = 0L
        private val ticks = { if (hurried) clock() else { taps += 10_000; clock() + taps } }
        val repo = SessionsRepository(conn, scope.backgroundScope, cache = files, clock = clock)
        var drafts = DraftStore(driver, app)
        var online = true

        /** The fleet lists the sessions at all. */
        var listed = true

        /** `s1` publishes a board. */
        var hasBoard = true
        var once = false
        var hook: String? = null
        var state = SessionState.Working
        var status: SessionStatus? = null
        var activity: Activity? = null
        var with: With? = null
        var finishedAt: Long? = null
        var needs: String? = null
        var outbox = outbox()
        private fun outbox() = Outbox(driver, repo.state, app, clock) { m, images, ago ->
            repo.reply(m.session, m.text, images, m.id, ago, m.dialog, m.answers.ifEmpty { null }, m.shown.ifEmpty { null }, m.follows)
        }

        init {
            Dispatchers.setMain(StandardTestDispatcher(scope.testScheduler))
        }

        lateinit var prompts: Prompts
        var boards = boards()
            private set
        private fun boards(): Boards {
            val reader = BoardReader(repo.state, conn, BoardCache(files), app, StandardTestDispatcher(scope.testScheduler), clock)
            prompts = Prompts(repo.state, conn::api, drafts, app, ticksOn)
            return Boards(BoardAnswers(AnswerSender(outbox, repo.state, clock), reader, drafts, app, LastSaid(app, ticksOn) { id -> conn.api()!!.lastMessage(id) }, clock, ticksOn), reader, BoardPictures(conn, app))
        }

        /** The prompts are kept on [main], as the app has them. */
        fun promptsOn(main: CoroutineDispatcher) {
            prompts = Prompts(repo.state, conn::api, drafts, CoroutineScope(app.coroutineContext + main), ticksOn)
        }

        private fun row() = FleetSession(
            machine = machine, sessionId = id, jobId = "j1", name = "shop assistant", state = state, status = status, activity = activity, finishedAt = finishedAt, needs = needs, with = with, profile = profile,
            board = BoardInfo("shop", 3, "${file.hashCode()}", "/home/user/j1/board.json").takeIf { hasBoard }, dialogHook = hook,
        )

        private fun rows() = if (!listed) emptyList() else listOf(row()) + listOfNotNull(
            *standing.map { (id, all) ->
                FleetSession(machine = machine, sessionId = id, jobId = "j-$id", name = id, profile = profileOf[id], otherIds = otherIds[id].orEmpty(), state = if (all.isEmpty()) SessionState.Working else SessionState.Blocked, status = if (all.isEmpty()) SessionStatus.Busy else SessionStatus.Waiting, waitingFor = "permission prompt".takeIf { all.isNotEmpty() }, promptHooks = all.map { it.first })
            }.toTypedArray(),
            other?.let { row().copy(sessionId = "s2", jobId = "j2", name = "bakery assistant", board = BoardInfo("bakery", 1, "${it.hashCode()}", "/home/user/j2/board.json")) },
        )

        private fun asker() = FleetSession(machine = "mini-2", sessionId = "a1", jobId = "ja", name = askerName, state = if (askerWorks) SessionState.Working else SessionState.Blocked, status = if (askerWorks) SessionStatus.Busy else SessionStatus.Waiting, profile = askerProfile, dialogHook = askerHook, needs = askerNeeds)
            .let { if (askerOnline) it else it.copy(offlineSince = 1) }

        /** The board's questions are those of a dialog of session `a1`, which can take answers from here. */
        fun asks(vararg questions: String, dialog: String = "t1") {
            askers = true
            askerProfile = "home"
            profile = "home"
            file = dialogBoard(dialog, *questions)
        }

        /** The board's questions are what `a1` asks in its text, and [text] is what it said last. */
        fun asksInText(vararg questions: String, text: String = SAID, id: String = "m1") {
            asks(*questions)
            file = textBoard(*questions)
            last = id to text
        }

        fun textBoard(vararg questions: String) = """{"v":1,"title":"shop","covers":[{"session":"a1","needs":"Shall I merge #12?"}],"questions":[${questions.joinToString(",")}]}"""

        fun dialogBoard(dialog: String, vararg questions: String) = """{"v":1,"title":"shop","covers":[{"session":"a1","dialog":"$dialog"}],"questions":[${questions.joinToString(",")}]}"""

        private fun snapshot() = Snapshot(
            machines = listOfNotNull(MachineInfo(name = "mini-2", online = askerOnline, capabilities = listOf(Capability.SHOWN_ANSWERS) + listOf(Capability.REPLY_AFTER).filter { after }).takeIf { askers }) + listOf(MachineInfo(name = machine, online = online, capabilities = listOf(Capability.PROMPT_ANSWERS) + if (once) listOf(Capability.REPLY_ONCE) else emptyList())),
            serverCapabilities = listOf(Capability.PROMPT_ANSWERS) + listOf(Capability.REPLY_AS_SHOWN, Capability.REPLY_AFTER).filter { straight } + if (once) listOf(Capability.REPLY_ONCE) else emptyList(),
            sessions = (if (online) rows() else emptyList()) + listOfNotNull(asker().takeIf { askers && askerOnline }),
            offlineSessions = (if (online) emptyList() else rows().map { it.copy(offlineSince = 1) }) + listOfNotNull(asker().takeIf { askers && !askerOnline }),
        )

        private suspend fun ByteChannel.event(s: Snapshot) {
            writeStringUtf8("event: snapshot\ndata: ${FleetJson.encodeToString(Snapshot.serializer(), s)}\n\n")
            flush()
        }

        /** The server says the fleet changed (or says the same again). */
        suspend fun push() {
            stream!!.event(snapshot())
            scope.runCurrent()
        }

        /** The session is in a turn. */
        suspend fun works() {
            state = SessionState.Working
            status = SessionStatus.Busy
            activity = Activity(ActivityKind.Active)
            finishedAt = null
            push()
        }

        /** Its turn ended, in state [to]: all the agent says then of most. [status] is null without a process. */
        fun ends(to: SessionState = SessionState.Done, status: SessionStatus? = SessionStatus.Idle) {
            state = to
            this.status = status
            activity = null
            finishedAt = scope.testScheduler.currentTime.takeIf { to == SessionState.Done || to == SessionState.Stopped }
        }

        suspend fun rests(to: SessionState = SessionState.Done, status: SessionStatus? = SessionStatus.Idle) {
            ends(to, status)
            push()
        }

        /** The session writes its board. */
        suspend fun writes(vararg questions: String) {
            file = board(*questions)
            push()
        }

        fun open(start: Boolean = true, session: String = "s1"): BoardViewModel {
            if (start) repo.start()
            return BoardViewModel(session, repo, boards, clock, ticks, prompts).also {
                it.screenShown()
                scope.runCurrent()
            }
        }

        /** The screen of [vm] is left, and gone. */
        fun close(vm: BoardViewModel) {
            vm.leave()
            ViewModelStore().run {
                put("vm", vm)
                clear()
            }
            scope.runCurrent()
        }

        /** The stream drops, and [meanwhile] happens until it is back. */
        suspend fun reconnect(meanwhile: suspend () -> Unit) {
            repo.stop()
            scope.runCurrent()
            meanwhile()
            repo.start()
            scope.runCurrent()
        }

        /** The app is killed and started again: what is on the device stays. */
        fun restart(session: String = "s1"): BoardViewModel {
            drafts.flush()
            app.cancel()
            app = running()
            drafts = DraftStore(driver, app)
            outbox = outbox()
            boards = boards()
            return open(start = false, session = session)
        }
    }

    private val BoardViewModel.now get() = ui.value
    private val BoardViewModel.shown get() = ui.value.current?.id
    private fun BoardViewModel.question(id: String) = ui.value.items.first { it.id == id }.question!!
    private fun BoardViewModel.answer(id: String) = ui.value.items.firstOrNull { it.id == id }?.answer
    private fun BoardViewModel.typed(id: String) = ui.value.items.firstOrNull { it.id == id }?.question?.let(::words).orEmpty()
    private fun BoardViewModel.yes(id: String) = question(id).let { pick(it, it.options[0]) }

    @Test
    fun aTapRightAfterTheirOwnStepCounts() = runTest {
        val f = Fleet(this)
        f.hurried = true
        val vm = f.open()
        advanceTimeBy(BoardViewModel.SETTLE_MS)
        vm.yes("Q1")
        // The next one came by itself; they go on, back, and pick one.
        for (step in listOf({ vm.step(1) }, { vm.step(-1) }, { vm.select("Q3") })) step()
        assertTrue(vm.yes("Q3"))
        assertTrue(!vm.yes("Q2"))
        vm.undo()
        runCurrent()
        assertEquals("Q3", vm.shown)
        assertTrue(vm.yes("Q3"))
        // The session's own question went from over it.
        advanceTimeBy(BoardViewModel.SETTLE_MS)
        vm.uncovered()
        assertTrue(!vm.yes("Q2"))
        advanceTimeBy(BoardViewModel.SETTLE_MS)
        assertTrue(vm.yes("Q2"))
    }

    @Test
    fun fetchesTheFileOnceForEachVersion() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        assertEquals("shop", vm.now.name)
        assertEquals(listOf("Q1", "Q2", "Q3"), vm.now.items.map { it.id })
        assertEquals("Q1", vm.shown)
        assertEquals(3, vm.now.waiting)
        f.push()
        f.push()
        advanceTimeBy(600_000)
        assertEquals(1, f.fetched, "no polling")
        f.writes(q("Q2"))
        assertEquals(2, f.fetched)
        assertEquals(listOf("Q2"), vm.now.items.map { it.id })
        // The list from the device is the one the server has: nothing to fetch.
        assertEquals("Q2", f.restart().shown)
        assertEquals(2, f.fetched)
    }

    @Test
    fun aTapAnswersAfterFiveSeconds() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        vm.yes("Q1")
        // The next question shows at once; the count is of those that still need an answer.
        assertEquals("Q2", vm.shown)
        assertEquals(2, vm.now.waiting)
        assertEquals("Yes", vm.now.holding?.answer?.label)
        advanceTimeBy(4_900)
        assertEquals(emptyList(), f.replies)
        advanceTimeBy(200)
        runCurrent()
        assertEquals(listOf("Q1: 1"), f.replies)
        // Sent is not taken: it stays on the list, as sent, whatever else changes.
        assertEquals(AnswerStep.Sent, vm.answer("Q1")?.step)
        assertEquals(Stand.OnItsWay, vm.now.items.last().stand)
        f.writes(q("Q1"), q("Q2"), q("Q3"), q("Q4"))
        assertEquals(AnswerStep.Sent, vm.answer("Q1")?.step)
        assertEquals("Q2", vm.shown)
        // Only a board without it says that it was taken.
        f.writes(q("Q2"), q("Q3"), q("Q4"))
        assertNull(vm.answer("Q1"))
        assertEquals(listOf("Q2", "Q3", "Q4"), vm.now.items.map { it.id })
        assertNull(vm.now.notice)
        assertEquals(1, f.replies.size)
    }

    @Test
    fun undoSendsNothingAndShowsTheQuestionAgain() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        vm.type(vm.question("Q1"), "make it blue")
        vm.say(vm.question("Q1"), "make it blue")
        assertEquals("Q2", vm.shown)
        advanceTimeBy(3_000)
        vm.undo()
        runCurrent()
        assertEquals("Q1", vm.shown)
        assertNull(vm.answer("Q1"))
        assertEquals("make it blue", vm.typed("Q1"))
        advanceTimeBy(60_000)
        assertEquals(emptyList(), f.replies)
    }

    @Test
    fun leavingOrAnsweringTheNextSendsAtOnce() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        vm.yes("Q1")
        vm.yes("Q2")
        runCurrent()
        assertEquals(listOf("Q1: 1"), f.replies)
        vm.leave()
        runCurrent()
        assertEquals(listOf("Q1: 1", "Q2: 1"), f.replies)
        advanceTimeBy(60_000)
        assertEquals(2, f.replies.size, "never twice")
        // The last one leaves nothing that needs an answer, and what is on its way in the list.
        vm.yes("Q3")
        assertTrue(vm.now.calm)
        assertEquals(3, vm.now.items.size)
    }

    @Test
    fun typedWordsStayUntilABoardSaysTheyArrived() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        vm.say(vm.question("Q1"), "make it blue")
        advanceTimeBy(5_100)
        runCurrent()
        assertEquals(listOf("Q1: make it blue"), f.replies)
        assertEquals("make it blue", vm.typed("Q1"), "sent, not known to have arrived")
        // Even over a restart of the app.
        val again = f.restart()
        assertEquals("make it blue", again.typed("Q1"))
        assertEquals(AnswerStep.Sent, again.answer("Q1")?.step)
        f.writes(q("Q2"), q("Q3"))
        assertEquals("", again.typed("Q1"))
        assertTrue(again.now.items.none { it.stand == Stand.Unsent })
        assertEquals("", f.drafts.load(DraftKeys.board("j1")).text)
    }

    @Test
    fun aRefusedAnswerComesBackAndGoesAgain() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        f.replyStatus = HttpStatusCode.BadRequest
        f.replyBody = """{"error":"mini-1 did not take it"}"""
        vm.say(vm.question("Q1"), "make it blue")
        advanceTimeBy(5_100)
        runCurrent()
        val a = assertNotNull(vm.answer("Q1"))
        assertEquals(AnswerStep.Failed, a.step)
        assertTrue(a.why!!.contains("did not take it"))
        // Its question needs an answer again, in its place, and the screen stays where it was.
        assertEquals(listOf("Q1", "Q2", "Q3"), vm.now.asks.map { it.id })
        assertEquals("Q2", vm.shown)
        assertEquals("Q1", vm.now.failedElsewhere?.id)
        assertEquals("make it blue", vm.typed("Q1"))
        f.replyStatus = HttpStatusCode.OK
        f.replyBody = """{"machine":"mini-1","result":{"ok":true}}"""
        // With 5 seconds to take it back, and then it is as it was.
        vm.again("Q1")
        assertEquals(AnswerStep.Holding, vm.answer("Q1")?.step)
        vm.undo()
        assertEquals(a, vm.answer("Q1"))
        vm.again("Q1")
        advanceTimeBy(5_100)
        runCurrent()
        assertEquals(AnswerStep.Sent, vm.answer("Q1")?.step)
        assertEquals(listOf("Q1: make it blue", "Q1: make it blue"), f.replies)
        assertEquals(1, f.outbox.messages.value.size)
    }

    @Test
    fun wordsChangedAfterAFailureAreWhatGoesAgain() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        f.replyStatus = HttpStatusCode.BadRequest
        f.replyBody = """{"error":"mini-1 did not take it"}"""
        vm.say(vm.question("Q1"), "make it blue")
        vm.leave()
        runCurrent()
        f.replyStatus = HttpStatusCode.OK
        f.replyBody = """{"machine":"mini-1","result":{"ok":true}}"""
        vm.type(vm.question("Q1"), "make it green")
        vm.again("Q1")
        vm.leave()
        runCurrent()
        assertEquals(listOf("Q1: make it blue", "Q1: make it green"), f.replies)
        assertEquals(AnswerStep.Sent, vm.answer("Q1")?.step)
        assertEquals("make it green", vm.typed("Q1"))
    }

    @Test
    fun anAnswerThatCannotGoYetIsKeptAndGoesByItself() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        f.replyStatus = HttpStatusCode.NotFound
        f.replyBody = """{"error":"machine mini-1 is offline (or still reconnecting)"}"""
        vm.say(vm.question("Q1"), "make it blue")
        vm.leave()
        runCurrent()
        // Its owner is done with it, and it says that it has not gone.
        assertEquals(AnswerStep.Waiting, vm.answer("Q1")?.step)
        assertEquals("“make it blue” is kept on this phone and goes to shop with the next try", standLine(vm.now.items.first { it.id == "Q1" }, "shop", 0))
        assertEquals(listOf("Q2", "Q3"), vm.now.asks.map { it.id })
        vm.yes("Q2")
        vm.leave()
        runCurrent()
        assertEquals("after your message before it", vm.answer("Q2")?.why)
        f.replyStatus = HttpStatusCode.OK
        f.replyBody = """{"machine":"mini-1","result":{"ok":true}}"""
        // The app being closed in between changes nothing.
        val again = f.restart()
        advanceTimeBy(2_000)
        runCurrent()
        assertEquals(AnswerStep.Sent, again.answer("Q1")?.step)
    }

    /** One answer that could not go yet, its screen closed. */
    private suspend fun TestScope.kept(f: Fleet, give: (BoardViewModel) -> Unit) {
        val vm = f.open()
        f.online = false
        give(vm)
        f.push()
        f.close(vm)
        assertEquals(1, f.outbox.messages.value.size)
        assertEquals(emptyList(), f.replies)
        f.log.clear()
    }

    @Test
    fun aKeptAnswerGoesOnlyOnceTheNewestListIsReadAndAsksIt() = runTest {
        val f = Fleet(this)
        kept(f) { it.yes("Q1") }
        // Nobody looks at it; the session is back with another list.
        f.online = true
        f.reconnect { f.file = board(q("Q1"), q("Q9")) }
        assertEquals(listOf("file s1", "s1 Q1: 1"), f.log)
        advanceTimeBy(600_000)
        assertEquals(listOf("file s1", "s1 Q1: 1"), f.log, "and once")
    }

    @Test
    fun aKeptAnswerNobodyAsksForDoesNotGoAndItsOwnerIsTold() = runTest {
        val f = Fleet(this)
        kept(f) { it.say(it.question("Q1"), "make it blue") }
        f.online = true
        f.reconnect { f.file = board(q("Q2"), q("Q3")) }
        advanceTimeBy(600_000)
        assertEquals(listOf("file s1"), f.log)
        assertEquals(emptyList(), f.outbox.messages.value)
        val vm = f.open(start = false)
        assertEquals("“make it blue” was not sent, and is kept in the list. No longer asked: Q1?", vm.now.notice)
        assertEquals("make it blue", vm.now.items.firstNotNullOf { it.unsent }.words)
    }

    @Test
    fun aListThatIsNotReadYetHoldsAnAnswerBack() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        vm.yes("Q1")
        // A newer list is known, and can't be read for now.
        f.fileStatus = HttpStatusCode.ServiceUnavailable
        f.writes(q("Q1", ""","why":"cheaper""""), q("Q2"))
        advanceTimeBy(5_100)
        runCurrent()
        assertEquals("once its newest list is read", vm.answer("Q1")?.why)
        // However long it takes.
        advanceTimeBy(600_000)
        assertEquals(emptyList(), f.replies)
        f.fileStatus = HttpStatusCode.OK
        advanceTimeBy(30_100)
        runCurrent()
        assertEquals(listOf("Q1: 1"), f.replies)
    }

    @Test
    fun itsOwnQuestionHoldsAnAnswerBack() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        f.hook = "t9" // It would answer the session's own question.
        f.push()
        vm.yes("Q1")
        advanceTimeBy(60_000)
        assertEquals("once its own question is answered", vm.answer("Q1")?.why)
        f.hook = null
        f.push()
        assertEquals(listOf("Q1: 1"), f.replies)
    }

    @Test
    fun theSameReplyOnTwoBoardsIsTwoAnswers() = runTest {
        val f = Fleet(this)
        f.other = board(q("Q1"))
        val shop = f.open()
        val bakery = f.open(start = false, session = "s2")
        f.replyStatus = HttpStatusCode.NotFound
        f.replyBody = """{"error":"machine mini-1 is offline (or still reconnecting)"}"""
        shop.yes("Q1")
        shop.leave()
        bakery.yes("Q1")
        bakery.leave()
        runCurrent()
        // Taken back in the shop's chat: the bakery's is not the shop's.
        f.outbox.takeBack(f.outbox.messages.value.first { it.session == "s1" }.id)
        runCurrent()
        assertEquals(AnswerStep.Failed, shop.answer("Q1")?.step)
        assertEquals(AnswerStep.Waiting, bakery.answer("Q1")?.step)
        // The shop asks no more: nothing of the bakery's is taken back, and each goes to its own.
        f.writes(q("Q2"))
        assertEquals(AnswerStep.Waiting, bakery.answer("Q1")?.step)
        f.log.clear()
        f.replyStatus = HttpStatusCode.OK
        f.replyBody = """{"machine":"mini-1","result":{"ok":true}}"""
        advanceTimeBy(60_000)
        runCurrent()
        assertEquals(listOf("s2 Q1: 1"), f.log)
        assertEquals(AnswerStep.Sent, bakery.answer("Q1")?.step)
    }

    @Test
    fun anotherBoardsAnswerOfTheSameWordsSaysNothingOfThisOne() = runTest {
        val f = Fleet(this)
        f.other = board(q("Q1"))
        val shop = f.open()
        val bakery = f.open(start = false, session = "s2")
        f.replyStatus = HttpStatusCode.BadRequest
        f.replyBody = """{"error":"mini-1 did not take it"}"""
        shop.yes("Q1")
        shop.leave()
        runCurrent()
        f.replyStatus = HttpStatusCode.OK
        f.replyBody = """{"machine":"mini-1","result":{"ok":true}}"""
        bakery.yes("Q1")
        bakery.leave()
        runCurrent()
        assertEquals(listOf(AnswerStep.Failed, AnswerStep.Sent), listOf(shop, bakery).map { it.answer("Q1")?.step })
        shop.again("Q1")
        shop.leave()
        runCurrent()
        assertEquals(listOf("s1 Q1: 1", "s2 Q1: 1", "s1 Q1: 1"), f.log.filter { "Q1" in it })
        assertEquals(listOf(AnswerStep.Sent, AnswerStep.Sent), listOf(shop, bakery).map { it.answer("Q1")?.step })
    }

    @Test
    fun anAnswerIsForTheQuestionAsItWasRead() = runTest {
        // Nothing says when it was asked; the id, and the reply, are the same.
        fun asks(text: String, options: String = """{"label":"Yes","send":"Q1: 1"}""") = """{"id":"Q1","text":"$text","options":[$options],"own_words":"Q1: "}"""
        val f = Fleet(this)
        f.file = board(asks("Delete the old cart?"))
        val vm = f.open()
        vm.yes("Q1")
        f.writes(asks("Delete the whole shop?"))
        assertEquals("“Yes” was not sent. The question has changed: Delete the old cart?", vm.now.notice)
        assertEquals("Delete the whole shop?", vm.now.current?.asked)
        assertEquals(Stand.Asks, vm.now.current?.stand)
        vm.noticed()
        // The same question, and another meaning of the answer.
        vm.yes("Q1")
        f.writes(asks("Delete the whole shop?", """{"label":"No","send":"Q1: 1"},{"label":"Yes","send":"Q1: 2"}"""))
        assertEquals("“Yes” was not sent. The answers to this have changed: Delete the whole shop?", vm.now.notice)
        advanceTimeBy(60_000)
        assertEquals(emptyList(), f.replies)
        // Words typed for the old one don't stand in the field of the new one.
        vm.noticed()
        vm.type(vm.question("Q1"), "never")
        f.writes(asks("Paint the shop?"))
        assertEquals("“never” was not sent, and is kept in the list. The question has changed: Delete the whole shop?", vm.now.notice)
        assertEquals("", vm.typed("Q1"))
        assertEquals("never" to "Delete the whole shop?", vm.now.items.firstNotNullOf { it.unsent }.let { it.words to it.asked })
    }

    @Test
    fun aQuestionThatCannotBeShownDoesNotCountAsAnswered() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        vm.yes("Q1")
        vm.leave()
        runCurrent()
        vm.yes("Q2")
        f.writes("""{"id":"Q1"}""", """{"id":"Q2"}""", q("Q3"))
        assertEquals(2, vm.now.unread)
        assertNull(vm.now.notice)
        advanceTimeBy(60_000)
        assertEquals(listOf("Q1: 1"), f.replies, "nothing tells whether Q2 still asks that")
        f.writes(q("Q1"), q("Q2"), q("Q3"))
        assertEquals(AnswerStep.Sent, vm.answer("Q1")?.step)
        assertEquals(listOf("Q1: 1", "Q2: 1"), f.replies)
    }

    @Test
    fun everyAnswerThatWasNotSentIsNamedUntilItsOwnerSawIt() = runTest {
        val f = Fleet(this)
        kept(f) { it.yes("Q1") }
        val again = f.open(start = false)
        f.online = true
        f.reconnect { f.file = board(q("Q2"), q("Q3")) }
        again.yes("Q2")
        f.writes(q("Q3"))
        val first = "“Yes” was not sent. No longer asked: Q1?"
        assertEquals(first, again.now.notice)
        // Another answer, another screen, another start of the app: still not seen.
        again.yes("Q3")
        assertEquals(first, again.now.notice)
        f.close(again)
        val later = f.restart()
        assertEquals(first, later.now.notice)
        later.noticed()
        assertEquals("“Yes” was not sent. No longer asked: Q2?", later.now.notice)
        later.noticed()
        assertNull(later.now.notice)
    }

    @Test
    fun aFullPhoneSaysSoAndKeepsWhatWasTyped() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        f.driver.full = true
        vm.type(vm.question("Q1"), "make it blue")
        advanceTimeBy(1_000)
        vm.say(vm.question("Q1"), "make it blue")
        assertEquals("Not sent: it can't be kept, this phone's storage is full", standLine(vm.now.items.first { it.id == "Q1" }, "shop", 0))
        assertEquals("Q1", vm.shown)
        advanceTimeBy(60_000)
        assertEquals(emptyList(), f.replies)
        f.driver.full = false
        // It fills up while the answer can still be taken back.
        vm.again("Q1")
        f.driver.full = true
        advanceTimeBy(5_100)
        runCurrent()
        assertEquals(AnswerStep.Failed, vm.answer("Q1")?.step)
        assertEquals("make it blue", vm.typed("Q1"))
        f.driver.full = false
        vm.again("Q1")
        vm.leave()
        runCurrent()
        assertEquals(listOf("Q1: make it blue"), f.replies)
        assertEquals("make it blue", f.restart().typed("Q1"))
    }

    @Test
    fun aSessionUnderAnotherIdHasTheSameBoard() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        vm.type(vm.question("Q2"), "not yet")
        vm.yes("Q1")
        f.id = "s1b"
        f.push()
        assertEquals(AnswerStep.Holding, vm.answer("Q1")?.step)
        val other = f.open(start = false, session = "s1b")
        assertEquals("not yet", other.typed("Q2"))
        assertEquals(AnswerStep.Holding, other.answer("Q1")?.step)
        other.leave()
        runCurrent()
        assertEquals("s1b Q1: 1", f.log.last())
        assertEquals(AnswerStep.Sent, vm.answer("Q1")?.step)
        assertEquals("not yet", f.restart("s1b").typed("Q2"))
    }

    @Test
    fun theSameWordsForTwoQuestionsAreTwoRows() = runTest {
        fun asks(text: String) = """{"id":"Q1","text":"$text"}"""
        val f = Fleet(this)
        f.file = board(asks("a?"))
        val vm = f.open()
        vm.type(vm.question("Q1"), "no")
        f.writes(asks("b?"))
        vm.type(vm.question("Q1"), "no")
        f.writes(asks("c?"))
        assertEquals(2, vm.now.items.count { it.stand == Stand.Unsent })
        assertEquals(vm.now.items.size, vm.now.items.distinctBy { it.id }.size)
    }

    @Test
    fun whileItConnectsNothingIsOnItsWay() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        f.repo.stop()
        vm.yes("Q1")
        vm.leave()
        runCurrent()
        assertEquals("once this phone is connected again", vm.answer("Q1")?.why)
        f.connects = false
        f.repo.start()
        runCurrent()
        assertEquals(AnswerStep.Waiting to "once this phone is connected", vm.answer("Q1")?.let { it.step to it.why })
        assertEquals(emptyList(), f.replies)
    }

    @Test
    fun whatIsDoneWithItInTheChatShows() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        f.refuse = { throw IllegalStateException("connection reset") }
        vm.yes("Q1")
        vm.yes("Q2")
        vm.leave()
        runCurrent()
        assertEquals(listOf(AnswerStep.Unsure, AnswerStep.Unsure), listOf("Q1", "Q2").map { vm.answer(it)?.step })
        val (one, two) = f.outbox.messages.value
        // The conversation shows the first after all.
        f.outbox.arrived("s1", mapOf(one.id to "row1"))
        runCurrent()
        assertEquals(AnswerStep.Sent, vm.answer("Q1")?.step)
        // The second is sent again from its bubble.
        f.refuse = null
        f.outbox.again(two.id)
        runCurrent()
        assertEquals(AnswerStep.Sent, vm.answer("Q2")?.step)
        assertEquals(listOf("Q3"), vm.now.asks.map { it.id })
        // The session has the first: it never goes again, however long the list still asks.
        advanceTimeBy(600_000)
        vm.again("Q1")
        vm.leave()
        runCurrent()
        assertEquals(listOf("Q1: 1", "Q2: 1", "Q2: 1"), f.replies)
        // The chat, read since, doesn't show the second.
        f.outbox.unseen(f.outbox.messages.value.single().id, true)
        runCurrent()
        assertEquals(AnswerStep.NotSeen, vm.answer("Q2")?.step)
        vm.again("Q2")
        vm.leave()
        runCurrent()
        assertEquals(listOf("Q1: 1", "Q2: 1", "Q2: 1", "Q2: 1"), f.replies)
        assertEquals(AnswerStep.Sent, vm.answer("Q2")?.step)
    }

    @Test
    fun anAnswerDeletedInTheChatIsNotOnItsWay() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        f.replyStatus = HttpStatusCode.NotFound
        f.replyBody = """{"error":"machine mini-1 is offline (or still reconnecting)"}"""
        vm.yes("Q1")
        vm.leave()
        runCurrent()
        val kept = assertNotNull(f.outbox.takeBack(f.outbox.messages.value.single().id))
        runCurrent()
        assertEquals(AnswerStep.Failed, vm.answer("Q1")?.step)
        f.outbox.putBack(kept)
        runCurrent()
        assertEquals(AnswerStep.Waiting, vm.answer("Q1")?.step)
    }

    @Test
    fun aServerThatDeliversOnceIsSentItAgainByItself() = runTest {
        val f = Fleet(this)
        f.once = true
        val vm = f.open()
        f.refuse = { throw IllegalStateException("connection reset") }
        vm.yes("Q1")
        vm.leave()
        runCurrent()
        assertEquals(AnswerStep.Waiting, vm.answer("Q1")?.step)
        f.refuse = null
        advanceTimeBy(2_000)
        runCurrent()
        assertEquals(AnswerStep.Sent, vm.answer("Q1")?.step)
    }

    @Test
    fun whatMayHaveArrivedDoesNotGoAgainOnceNobodyAsks() = runTest {
        val f = Fleet(this)
        f.once = true
        val vm = f.open()
        f.refuse = { throw IllegalStateException("connection reset") }
        vm.yes("Q1")
        vm.leave()
        runCurrent()
        f.refuse = null
        f.writes(q("Q2"), q("Q3"))
        advanceTimeBy(600_000)
        assertEquals(listOf("Q1: 1"), f.replies)
        // It counts as taken, and the chat says that nothing can tell.
        assertNull(vm.now.notice)
        assertEquals(OutState.Unsure, f.outbox.messages.value.single().state)
        // Nor when its owner sends it again there.
        f.outbox.again(f.outbox.messages.value.single().id)
        advanceTimeBy(600_000)
        assertEquals(listOf("Q1: 1"), f.replies)
    }

    @Test
    fun aDroppedConnectionIsNotCalledUnsent() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        f.refuse = { throw IllegalStateException("connection reset") }
        vm.yes("Q1")
        advanceTimeBy(5_100)
        runCurrent()
        assertEquals(AnswerStep.Unsure, vm.answer("Q1")?.step)
        assertEquals(Stand.Asks, vm.now.items.first { it.id == "Q1" }.stand)
        // It had arrived: the board says so, with no word of it being no longer asked.
        f.writes(q("Q2"), q("Q3"))
        assertNull(vm.now.notice)
        assertEquals(listOf("Q2", "Q3"), vm.now.items.map { it.id })
    }

    @Test
    fun aQuestionThatWentIsNotAnswered() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        vm.select("Q2")
        vm.yes("Q2")
        assertEquals("Q3", vm.shown)
        f.writes(q("Q1"), q("Q3"))
        assertEquals("“Yes” was not sent. No longer asked: Q2?", vm.now.notice)
        vm.noticed()
        advanceTimeBy(60_000)
        assertEquals(emptyList(), f.replies)
        // The one shown goes: the next in line, and the notice says which went.
        vm.select("Q1")
        f.writes(q("Q3"))
        assertEquals("Q3", vm.shown)
        assertEquals("No longer asked: Q1?", vm.now.notice)
        f.writes(q("Q1"), q("Q3"))
        assertNull(vm.now.notice, "it is asked again")
        f.writes(q("Q3"))
        assertNull(vm.now.notice, "not the one shown")
        vm.select("Q3")
        f.writes(q("Q5"))
        assertEquals("No longer asked: Q3?", vm.now.notice)
        vm.noticed()
        assertNull(vm.now.notice)
    }

    @Test
    fun wordsForAQuestionThatWentAreKept() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        vm.type(vm.question("Q1"), "make it blue")
        vm.type(vm.question("Q2"), "not yet")
        f.writes(q("Q3"))
        // Shown in place of the question it was typed for.
        val shown = assertNotNull(vm.now.current)
        assertEquals(Stand.Unsent, shown.stand)
        assertEquals("make it blue", shown.unsent?.words)
        assertEquals(2, vm.now.items.count { it.stand == Stand.Unsent })
        assertEquals(1, vm.now.waiting)
        // Also after a restart, until their owner is done with them.
        val again = f.restart()
        val kept = again.now.items.mapNotNull { it.unsent }
        assertEquals(listOf("make it blue", "not yet"), kept.map { it.words })
        kept.forEach(again::discard)
        runCurrent()
        assertEquals(listOf("Q3"), again.now.items.map { it.id })
    }

    @Test
    fun anAppClosedInBetweenClaimsNothing() = runTest {
        val f = Fleet(this)
        f.open().yes("Q1")
        val vm = f.restart()
        assertEquals(AnswerStep.Failed, vm.answer("Q1")?.step)
        assertEquals("the app was closed first", vm.answer("Q1")?.why)
        assertEquals(3, vm.now.waiting)
    }

    @Test
    fun offlineShowsTheLastListWithoutAnswers() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        f.online = false
        f.push()
        assertTrue(vm.now.offline)
        assertEquals("Q1", vm.shown)
        vm.type(vm.question("Q1"), "later")
        vm.yes("Q1")
        vm.say(vm.question("Q1"), "later")
        advanceTimeBy(60_000)
        assertEquals(emptyList(), f.replies)
        assertNull(vm.answer("Q1"))
        assertEquals("later", vm.typed("Q1"))
        f.online = true
        f.push()
        assertTrue(!vm.now.offline)
        assertEquals("later", vm.typed("Q1"))
    }

    @Test
    fun aMachineThatWentMeanwhileGetsNothing() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        vm.yes("Q1")
        f.online = false
        f.push()
        advanceTimeBy(5_100)
        runCurrent()
        assertEquals(emptyList(), f.replies)
        assertEquals(AnswerStep.Waiting, vm.answer("Q1")?.step)
        assertEquals("once mini-1 is back", vm.answer("Q1")?.why)
    }

    @Test
    fun theUnpreparedComeLastAndKeptOnesNeedNothing() = runTest {
        val f = Fleet(this)
        f.file = board(q("Q1", ""","prepared":false"""), q("Q2", ""","state":"kept","answer":"Yes""""), q("Q3"))
        val vm = f.open()
        assertEquals(listOf("Q3", "Q1", "Q2"), vm.now.items.map { it.id })
        assertEquals(listOf(Stand.Asks, Stand.Asks, Stand.Kept), vm.now.items.map { it.stand })
        assertEquals(2, vm.now.waiting)
        // A new question goes in its place; the one being read stays on screen.
        f.writes(q("Q4"), q("Q3"), q("Q1", ""","prepared":false"""))
        assertEquals("Q3", vm.shown)
        f.writes(q("Q2", ""","state":"kept","answer":"Yes""""))
        assertTrue(vm.now.calm)
    }

    @Test
    fun aListThatCannotBeFetchedIsTriedAgainAndTheOldOneSaysSo() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        f.fileStatus = HttpStatusCode.NotFound
        f.writes(q("Q9"))
        assertEquals("no such file", vm.now.error)
        assertEquals("Q1", vm.shown)
        val tried = f.fetched
        f.push()
        assertEquals(tried, f.fetched, "not on every snapshot")
        f.fileStatus = HttpStatusCode.OK
        advanceTimeBy(2_100)
        runCurrent()
        assertNull(vm.now.error)
        assertEquals("Q9", vm.shown)
    }

    @Test
    fun picturesAreFetchedOnce() = runTest {
        val f = Fleet(this)
        f.file = board(q("Q1", ""","pictures":[{"path":"/home/user/1.png"},{"path":"/home/user/.ssh/id_rsa"}]"""))
        val vm = f.open()
        val q = vm.question("Q1")
        val before = f.fetched
        vm.picture(q, q.pictures[0])
        val p = vm.picture(q, q.pictures[0])
        runCurrent()
        assertIs<PictureState.Loaded>(p.value)
        assertEquals(before + 1, f.fetched)
        // Never asked for.
        assertIs<PictureState.Failed>(vm.picture(q, q.pictures[1]).value)
        assertEquals(before + 1, f.fetched)
    }

    @Test
    fun aPictureIsLookedForWhereItsSessionRunsNow() = runTest {
        val f = Fleet(this)
        f.file = board(q("Q1", ""","pictures":[{"path":"/home/user/1.png"}]"""))
        val vm = f.open()
        val q = vm.question("Q1")
        f.pictures = HttpStatusCode.NotFound
        // As the screen holds it.
        val p = vm.picture(q, q.pictures[0])
        runCurrent()
        assertIs<PictureState.Failed>(p.value)
        f.pictures = HttpStatusCode.OK
        f.machine = "mini-2"
        f.push()
        assertEquals("file s1 mini-2", f.log.last())
        assertIs<PictureState.Loaded>(p.value)
    }

    /** Its answer's line, without the time in it. */
    private fun BoardViewModel.line(id: String) = standLine(ui.value.items.first { it.id == id }, "shop", 0) { 0 }

    @Test
    fun theSecondTapOfADoubleTapIsNotAnAnswerToTheNextQuestion() = runTest {
        val f = Fleet(this)
        f.hurried = true
        val vm = f.open()
        // It came where the list of sessions was, or nothing.
        assertTrue(!vm.yes("Q1"))
        advanceTimeBy(BoardViewModel.SETTLE_MS)
        assertTrue(vm.yes("Q1"))
        advanceTimeBy(120)
        assertEquals("Q2", vm.shown)
        assertTrue(!vm.yes("Q2"), "still meant for Q1")
        assertTrue(!vm.say(vm.question("Q2"), "make it blue"))
        assertEquals("Q2", vm.shown)
        advanceTimeBy(BoardViewModel.SETTLE_MS)
        assertTrue(vm.yes("Q2"))
        // A new list puts another question under the finger.
        advanceTimeBy(BoardViewModel.SETTLE_MS)
        assertEquals("Q3", vm.shown)
        f.writes(q("Q4"))
        assertEquals("Q4", vm.shown)
        assertTrue(!vm.yes("Q4"))
        // Or the same one, with something else to look at.
        advanceTimeBy(BoardViewModel.SETTLE_MS)
        f.writes(q("Q4", ""","detail":"It costs twice as much.""""))
        assertTrue(!vm.yes("Q4"))
        advanceTimeBy(BoardViewModel.SETTLE_MS)
        assertTrue(vm.yes("Q4"))
        // Nor when one comes where nothing was asked, also if that is the one shown last.
        assertTrue(vm.now.calm)
        advanceTimeBy(BoardViewModel.SETTLE_MS)
        for (id in listOf("Q5", "Q5")) {
            f.writes(q(id))
            assertEquals(id, vm.shown)
            assertTrue(!vm.yes(id), id)
            f.writes()
            assertTrue(vm.now.calm)
            advanceTimeBy(BoardViewModel.SETTLE_MS)
        }
    }

    @Test
    fun aSecondAnswerToAQuestionIsNotTakenWhileTheFirstIsOnItsWay() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        val q1 = vm.question("Q1")
        vm.pick(q1, q1.options[0])
        vm.pick(q1, q1.options[1])
        assertEquals("Yes", vm.now.holding?.answer?.label)
        vm.leave()
        runCurrent()
        vm.pick(q1, q1.options[1])
        vm.leave()
        runCurrent()
        assertEquals(listOf("Q1: 1"), f.replies)
    }

    @Test
    fun whatMayHaveArrivedIsNeverCalledNotSent() = runTest {
        val f = Fleet(this)
        f.once = true
        val vm = f.open()
        f.refuse = { throw IllegalStateException("connection reset") }
        vm.yes("Q1")
        vm.leave()
        runCurrent()
        assertEquals("Not confirmed yet: “Yes” may have arrived, and goes to shop again with the next try", vm.line("Q1"))
        // The next try is refused: that says nothing of the first.
        f.refuse = null
        f.replyStatus = HttpStatusCode.BadRequest
        f.replyBody = """{"error":"mini-1 did not take it"}"""
        advanceTimeBy(2_000)
        runCurrent()
        assertEquals(AnswerStep.Unsure, vm.answer("Q1")?.step)
        assertEquals("“Yes” may have arrived. The last try did not: mini-1 did not take it", vm.line("Q1"))
        // Nor is it called unsent when its owner tries again, or once nobody asks any more.
        vm.again("Q1")
        vm.leave()
        runCurrent()
        assertEquals(AnswerStep.Unsure, vm.answer("Q1")?.step)
        f.writes(q("Q2"))
        assertNull(vm.now.notice)
        assertNull(vm.answer("Q1"))
    }

    @Test
    fun anAnswerThatAnotherReplacesDoesNotGo() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        f.replyStatus = HttpStatusCode.NotFound
        f.replyBody = """{"error":"no such session"}"""
        vm.yes("Q1")
        vm.leave()
        runCurrent()
        f.listed = false
        f.push()
        advanceTimeBy(120_000)
        runCurrent()
        assertEquals("Not sent: the session is gone", vm.line("Q1"))
        val sent = f.replies.size
        // They answer otherwise, and within the 5 seconds the session is back.
        val q1 = vm.question("Q1")
        vm.pick(q1, q1.options[1])
        f.replyStatus = HttpStatusCode.OK
        f.replyBody = """{"machine":"mini-1","result":{"ok":true}}"""
        f.listed = true
        f.push()
        advanceTimeBy(4_000)
        runCurrent()
        assertEquals(emptyList(), f.replies.drop(sent))
        // Taken back, the first is their answer again, and goes.
        vm.undo()
        runCurrent()
        assertEquals(listOf("Q1: 1"), f.replies.drop(sent))
    }

    @Test
    fun onlyTheAnswerThatReplacedItGoes() = runTest {
        for (stopped in listOf(false, true)) {
            val f = Fleet(this)
            var vm = f.open()
            f.replyStatus = HttpStatusCode.BadRequest
            f.replyBody = """{"error":"mini-1 did not take it"}"""
            vm.yes("Q1")
            vm.leave()
            runCurrent()
            assertEquals(1, f.outbox.messages.value.size, "it stays in the chat, to send again")
            f.replyStatus = HttpStatusCode.OK
            f.replyBody = """{"machine":"mini-1","result":{"ok":true}}"""
            val q1 = vm.question("Q1")
            vm.pick(q1, q1.options[1])
            if (stopped) vm = f.restart() else vm.leave()
            runCurrent()
            assertEquals(if (stopped) emptyList() else listOf("Q1: 2"), f.outbox.messages.value.map { it.text })
            assertEquals(if (stopped) AnswerStep.Failed else AnswerStep.Sent, vm.answer("Q1")?.step)
            f.repo.stop()
        }
    }

    @Test
    fun nothingGoesForWhatItsOwnerHasNotSeen() = runTest {
        val seen = q("Q1", ""","detail":"It costs 5.","pictures":[{"path":"/home/user/1.png","caption":"Small"}]""")
        for (now in listOf(seen.replace("costs 5", "costs 500"), seen.replace("1.png", "2.png"), seen.replace("Small", "Large"))) {
            val f = Fleet(this)
            f.file = board(seen)
            val vm = f.open()
            vm.yes("Q1")
            f.writes(now)
            advanceTimeBy(60_000)
            assertEquals(emptyList(), f.replies)
            // It is asked again, with what they had chosen.
            assertEquals("Q1", vm.shown)
            assertEquals(Stand.Asks to "Yes", vm.now.current?.let { it.stand to it.answer?.label })
            assertEquals("Not sent: what there is to see here has changed since you answered", vm.line("Q1"))
            assertNull(vm.now.notice)
            vm.again("Q1")
            vm.leave()
            runCurrent()
            assertEquals(listOf("Q1: 1"), f.replies)
            assertEquals(AnswerStep.Sent, vm.answer("Q1")?.step)
            f.repo.stop()
        }
    }

    @Test
    fun aKeptAnswerAlsoWaitsForWhatIsNewToSee() = runTest {
        val f = Fleet(this)
        f.file = board(q("Q1", ""","detail":"It costs 5.""""))
        kept(f) { vm -> vm.type(vm.question("Q1"), "make it blue"); vm.say(vm.question("Q1"), "make it blue") }
        val vm = f.open(start = false)
        f.online = true
        f.reconnect { f.file = board(q("Q1", ""","detail":"It costs 500."""")) }
        advanceTimeBy(60_000)
        assertEquals(emptyList(), f.replies)
        assertEquals("make it blue", vm.typed("Q1"))
        assertEquals("make it blue", vm.now.current?.answer?.label)
        // One the machine refused, sent again as they read it now.
        f.replyStatus = HttpStatusCode.BadRequest
        vm.again("Q1")
        vm.leave()
        runCurrent()
        f.replyStatus = HttpStatusCode.OK
        f.writes(q("Q1", ""","detail":"It costs 50.""""))
        vm.again("Q1")
        vm.leave()
        runCurrent()
        assertEquals(AnswerStep.Sent, vm.answer("Q1")?.step)
    }

    @Test
    fun whatMayHaveArrivedGoesAgainForWhatIsNewToSee() = runTest {
        val f = Fleet(this)
        f.file = board(q("Q1", ""","detail":"It costs 5.""""))
        val vm = f.open()
        f.refuse = { throw IllegalStateException("connection reset") }
        vm.yes("Q1")
        vm.leave()
        runCurrent()
        f.refuse = null
        f.writes(q("Q1", ""","detail":"It costs 500.""""))
        assertEquals(AnswerStep.Unsure, vm.answer("Q1")?.step, "it may have arrived all the same")
        // Its owner sends it again, reading what is there now.
        vm.again("Q1")
        vm.leave()
        runCurrent()
        assertEquals(listOf("Q1: 1", "Q1: 1"), f.replies)
        assertEquals(AnswerStep.Sent, vm.answer("Q1")?.step)
    }

    private fun BoardViewModel.sent(id: String) {
        yes(id)
        leave()
    }

    /** What the line under an answer to shop says once it has it, and nothing about reading. */
    private fun assertHas(line: String?, what: String? = null) = assertTrue(line!!.startsWith("shop has “Yes” since") && "reads" !in line, "$what: $line")

    private val minute = 60_000L

    @Test
    fun aQuestionStillAskedByASessionThatIsQuietIsShownAgain() = runTest {
        val f = Fleet(this)
        f.file = board(q("Q1"))
        val vm = f.open()
        f.works()
        vm.sent("Q1")
        runCurrent()
        assertTrue(vm.now.calm)
        // It works on, and reads it at its next step.
        advanceTimeBy(20 * minute)
        f.push()
        assertTrue(vm.now.calm)
        assertTrue(vm.line("Q1")!!.endsWith("and reads it at its next step"), vm.line("Q1"))
        f.rests()
        assertHas(vm.line("Q1"))
        advanceTimeBy(BoardAnswers.QUIET_MS - 1)
        runCurrent()
        assertTrue(vm.now.calm)
        advanceTimeBy(1)
        runCurrent()
        // As the row counts it: with what they answered, which the session has.
        assertEquals(1, vm.now.waiting)
        assertEquals("Q1" to "Yes", vm.now.current?.let { it.id to it.answer?.label })
        assertTrue(vm.line("Q1")!!.startsWith("shop has “Yes” since") && vm.line("Q1")!!.endsWith("and still asks this"), vm.line("Q1"))
        assertNull(vm.now.failedElsewhere)
        // Not the same again: it has that. Another answer, if they want.
        vm.again("Q1")
        vm.leave()
        runCurrent()
        assertEquals(listOf("Q1: 1"), f.replies)
        val q1 = vm.question("Q1")
        vm.pick(q1, q1.options[1])
        vm.leave()
        runCurrent()
        assertEquals(listOf("Q1: 1", "Q1: 2"), f.replies)
        // That one counts anew, however quiet the session is.
        advanceTimeBy(5_000)
        f.push()
        advanceTimeBy(BoardAnswers.ASKED_STILL_MS - 5_001)
        runCurrent()
        assertTrue(vm.now.calm)
        advanceTimeBy(1)
        runCurrent()
        assertEquals("Q1" to "No", vm.now.current?.let { it.id to it.answer?.label })
        // Off the list it was read, and nothing is said of it.
        f.writes()
        assertNull(vm.now.notice)
    }

    /** Most turns end without a word of what the session does now: it is done, or Claude Code guesses that it is blocked. */
    @Test
    fun howeverItsTurnEndedTheQuestionComesBack() = runTest {
        for (end in listOf(SessionState.Done, SessionState.Blocked)) for (ahead in listOf(0L, 2 * minute, -2 * minute)) {
            suspend fun after(how: String, meanwhile: suspend Fleet.(BoardViewModel, suspend () -> Unit) -> BoardViewModel) {
                val what = "$end, $how, the phone's clock $ahead ms ahead"
                val f = Fleet(this)
                advanceTimeBy(3 * minute)
                f.ahead = ahead
                f.file = board(q("Q1"))
                val first = f.open()
                f.works()
                first.sent("Q1")
                advanceTimeBy(BoardAnswers.ASKED_STILL_MS)
                val vm = f.meanwhile(first) {
                    advanceTimeBy(minute)
                    f.ends(end)
                }
                assertTrue(vm.now.calm, what)
                assertHas(vm.line("Q1"), what)
                advanceTimeBy(BoardAnswers.QUIET_MS - 1)
                runCurrent()
                assertTrue(vm.now.calm, what)
                advanceTimeBy(1)
                runCurrent()
                assertEquals("Q1", vm.shown, what)
                f.repo.stop()
                runCurrent()
            }
            after("the app open") { vm, ends -> ends(); push(); vm }
            after("the app away") { vm, ends -> reconnect { ends() }; vm }
            after("the app closed") { _, ends ->
                repo.stop()
                ends()
                val vm = restart()
                repo.start()
                runCurrent()
                vm
            }
        }
    }

    @Test
    fun aQuestionComesBackOnlyWhileItsNewestBoardIsKnownToAskIt() = runTest {
        val f = Fleet(this)
        f.file = board(q("Q1"))
        val first = f.open()
        first.sent("Q1")
        advanceTimeBy(minute)
        // The app is opened again an hour later, before the server has said anything.
        f.repo.stop()
        advanceTimeBy(60 * minute)
        val vm = f.restart()
        val q1 = vm.question("Q1")
        suspend fun calm(why: String) {
            advanceTimeBy(BoardAnswers.QUIET_MS * 2)
            runCurrent()
            assertTrue(vm.now.calm, why)
            assertEquals(0, vm.now.waiting, why)
            vm.pick(q1, q1.options[1])
            vm.leave()
            runCurrent()
            assertEquals(listOf("Q1: 1"), f.replies, why)
            assertEquals(Stand.OnItsWay to "Yes", vm.now.items.single().let { it.stand to it.answer?.label }, why)
        }
        calm("nothing is known")
        f.online = false
        f.repo.start()
        runCurrent()
        calm("its machine is offline")
        // Another list than the one read last: until it is here, nobody knows what is on it.
        f.file = board(q("Q1"), q("Q2", ""","state":"kept","answer":"Yes""""))
        f.fileStatus = HttpStatusCode.NotFound
        f.online = true
        f.push()
        calm("the newest list isn't here")
        f.fileStatus = HttpStatusCode.OK
        vm.reload()
        runCurrent()
        assertEquals("Q1", vm.shown)
        assertEquals(1, vm.now.waiting)
        vm.pick(q1, q1.options[1])
        vm.leave()
        runCurrent()
        assertEquals(listOf("Q1: 1", "Q1: 2"), f.replies)
    }

    @Test
    fun whatItsSessionMayStillReadIsNotAskedAgain() = runTest {
        suspend fun after(what: String, returns: Boolean, line: String?, change: suspend Fleet.() -> Unit) {
            val f = Fleet(this)
            f.file = board(q("Q1"))
            val vm = f.open()
            f.works()
            vm.sent("Q1")
            advanceTimeBy(minute)
            f.change()
            f.push()
            if (line == null) assertHas(vm.line("Q1"), what) else assertTrue(vm.line("Q1")!!.endsWith(" and reads it $line"), "$what: ${vm.line("Q1")}")
            advanceTimeBy(BoardAnswers.ASKED_STILL_MS * 3)
            f.push()
            assertEquals(!returns, vm.now.calm, what)
            f.repo.stop()
            runCurrent()
        }
        after("it works on", false, "at its next step") { }
        after("it retries the model", false, "at its next step") { activity = Activity(ActivityKind.Stalled) }
        after("it asks something itself", false, "after its own question") { rests(SessionState.Blocked, SessionStatus.Waiting) }
        after("another session has what it asks", false, "after its own question") { rests(SessionState.Blocked, SessionStatus.Waiting); with = With("bakery", "s2") }
        after("so does its hook", false, "after its own question") { rests(); hook = "t1" }
        after("it waits for an approval", false, "after an approval it waits for") { rests(SessionState.Blocked, SessionStatus.Waiting); needs = "approve Bash" }
        after("it is done, and in a turn", false, null) { rests(status = SessionStatus.Busy) }
        after("it is done, and at a question", false, null) { rests(status = SessionStatus.Waiting) }
        after("it is away", false, null) { rests(); online = false }
        after("it went away in a turn", false, null) { online = false }
        after("its process ended with a question", true, null) { rests(SessionState.Blocked, null) }
        after("only its background work goes on", true, null) { rests(SessionState.Working); activity = Activity(ActivityKind.Background) }
        after("it stopped", true, null) { rests(SessionState.Stopped, null) }
    }

    /** What runs when an answer arrives may end before the turn that reads it, which can take long. */
    @Test
    fun aQuestionDoesNotComeBackInTheTurnThatReadsItsAnswer() = runTest {
        val f = Fleet(this)
        f.file = board(q("Q1"))
        val vm = f.open()
        f.works()
        vm.sent("Q1")
        advanceTimeBy(10_000)
        f.rests()
        advanceTimeBy(2_000)
        f.works()
        repeat(12) {
            advanceTimeBy(minute)
            f.push()
            assertTrue(vm.now.calm, "after $it min")
        }
        f.rests()
        advanceTimeBy(BoardAnswers.QUIET_MS - 1)
        runCurrent()
        assertTrue(vm.now.calm)
        advanceTimeBy(1)
        runCurrent()
        assertEquals("Q1", vm.shown)
    }

    @Test
    fun theQuietIsSeenInOneGo() = runTest {
        suspend fun after(what: String, between: suspend Fleet.() -> Unit) {
            val f = Fleet(this)
            f.file = board(q("Q1"))
            val vm = f.open()
            f.works()
            vm.sent("Q1")
            advanceTimeBy(BoardAnswers.ASKED_STILL_MS)
            f.rests()
            advanceTimeBy(BoardAnswers.QUIET_MS - 1_000)
            f.between()
            f.rests()
            advanceTimeBy(BoardAnswers.QUIET_MS - 1)
            runCurrent()
            assertTrue(vm.now.calm, what)
            advanceTimeBy(1)
            runCurrent()
            assertEquals("Q1", vm.shown, what)
            f.repo.stop()
            runCurrent()
        }
        after("a turn") { works(); advanceTimeBy(500) }
        after("a question of its own") { rests(SessionState.Blocked, SessionStatus.Waiting) }
        after("no connection") { reconnect { } }
        after("its machine was away") { online = false; push(); online = true }
    }

    @Test
    fun aLookOfTwentySecondsAnHourLaterIsEnough() = runTest {
        val f = Fleet(this)
        f.file = board(q("Q1"))
        val first = f.open()
        f.works()
        first.sent("Q1")
        runCurrent()
        f.repo.stop()
        f.ends()
        advanceTimeBy(60 * minute)
        val vm = f.restart()
        f.repo.start()
        runCurrent()
        assertTrue(vm.now.calm)
        advanceTimeBy(20_000)
        assertEquals("Q1", vm.shown)
    }

    /** What came back stays, whatever the session does while they answer it. */
    @Test
    fun aQuestionThatCameBackStaysThroughTheSessionsTurns() = runTest {
        val f = Fleet(this)
        f.file = board(q("Q1"))
        val first = f.open()
        f.works()
        first.sent("Q1")
        // Read long before it is asked again, and never quiet since.
        advanceTimeBy(10_000)
        f.rests()
        advanceTimeBy(BoardAnswers.QUIET_MS)
        f.works()
        assertHas(first.line("Q1"))
        f.rests(SessionState.Blocked, SessionStatus.Waiting)
        assertHas(first.line("Q1"))
        f.works()
        assertTrue(first.now.calm)
        advanceTimeBy(BoardAnswers.ASKED_STILL_MS)
        runCurrent()
        assertEquals("Q1", first.shown)
        // The app is closed, and opened in the turn.
        f.repo.stop()
        val vm = f.restart()
        f.repo.start()
        runCurrent()
        assertEquals("Q1" to 1, vm.shown to vm.now.waiting)
        vm.type(vm.question("Q1"), "Only on Mondays")
        f.rests()
        f.works()
        assertEquals("Q1" to 1, vm.shown to vm.now.waiting)
        assertTrue(vm.say(vm.question("Q1"), "Only on Mondays"))
        vm.leave()
        advanceTimeBy(5_000)
        f.push()
        assertEquals(listOf("Q1: 1", "Q1: Only on Mondays"), f.replies)
        // The new answer starts anew: nobody saw it read.
        advanceTimeBy(BoardAnswers.ASKED_STILL_MS * 2)
        f.push()
        assertTrue(vm.now.calm)
        assertTrue(vm.line("Q1")!!.endsWith("and reads it at its next step"), vm.line("Q1"))
    }

    /** Quiet before it had the answer says nothing of it. */
    @Test
    fun theQuietCountsFromWhenItHadTheAnswer() = runTest {
        val f = Fleet(this)
        f.file = board(q("Q1"))
        val vm = f.open()
        f.refuse = { throw IllegalStateException("connection reset") }
        vm.sent("Q1")
        runCurrent()
        f.rests()
        advanceTimeBy(10 * minute)
        f.push()
        f.outbox.arrived("s1", mapOf(f.outbox.messages.value.single().id to "row1"))
        advanceTimeBy(BoardAnswers.QUIET_MS - 1)
        runCurrent()
        assertEquals(false, vm.answer("Q1")?.read)
        advanceTimeBy(1)
        runCurrent()
        assertEquals(true, vm.answer("Q1")?.read)
    }

    @Test
    fun whatIsNotTakenIsNotSaidToBe() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        val q1 = vm.question("Q1")
        vm.sent("Q1")
        runCurrent()
        // It went on its way as they tapped Send again.
        vm.select("Q1")
        assertEquals(listOf(false, false, false), listOf(vm.pick(q1, q1.options[1]), vm.say(q1, "Only on Mondays"), vm.again("Q1")))
        assertEquals("Q1" to "Only on Mondays", vm.shown to vm.typed("Q1"))
        f.driver.full = true
        assertEquals(false, vm.yes("Q2"))
        f.driver.full = false
        assertEquals(true, vm.yes("Q2"))
        assertEquals(listOf("Q1: 1"), f.replies)
    }

    /** Nothing in the fleet has to change for that. */
    @Test
    fun theQuietCountsFromWhenItsQuestionsAreOpened() = runTest {
        val f = Fleet(this)
        f.file = board(q("Q1"))
        f.other = board(q("B1"))
        val first = f.open()
        f.works()
        first.sent("Q1")
        advanceTimeBy(BoardAnswers.ASKED_STILL_MS)
        f.repo.stop()
        f.ends()
        f.restart("s2")
        f.repo.start()
        runCurrent()
        val vm = f.open(start = false)
        assertTrue(vm.now.calm)
        advanceTimeBy(BoardAnswers.QUIET_MS)
        runCurrent()
        assertEquals("Q1", vm.shown)
    }

    /** The app sees what the session does whether its questions are open or not. */
    @Test
    fun theQuietCountsWithoutTheScreen() = runTest {
        val f = Fleet(this)
        f.file = board(q("Q1"))
        val first = f.open()
        f.works()
        first.sent("Q1")
        f.close(first)
        advanceTimeBy(BoardAnswers.ASKED_STILL_MS)
        f.rests()
        advanceTimeBy(BoardAnswers.QUIET_MS / 2)
        val vm = f.open(start = false)
        advanceTimeBy(BoardAnswers.QUIET_MS / 2 - 1)
        runCurrent()
        assertTrue(vm.now.calm)
        advanceTimeBy(1)
        runCurrent()
        assertEquals("Q1", vm.shown)
    }

    /** That the session has an answer may be learned late. */
    @Test
    fun anAnswerLearnedLateToHaveArrivedCountsFromThen() = runTest {
        suspend fun after(what: String, step: AnswerStep, line: String? = null, sending: Fleet.() -> Unit, later: suspend Fleet.() -> Unit) {
            val f = Fleet(this)
            f.file = board(q("Q1"))
            f.sending()
            val vm = f.open()
            // It has no process.
            f.rests(status = null)
            vm.sent("Q1")
            advanceTimeBy(1_000)
            // The list shows what was sent as taken up, whatever became of it.
            f.push()
            advanceTimeBy(60 * minute)
            f.push()
            assertEquals(step, vm.answer("Q1")?.step, what)
            if (line != null) assertEquals(line, vm.line("Q1"), what)
            f.later()
            runCurrent()
            assertEquals(AnswerStep.Sent, vm.answer("Q1")?.step, what)
            // Once the agent has told: stopped again, it has it all the same.
            advanceTimeBy(5_000)
            f.status = null
            f.push()
            advanceTimeBy(BoardAnswers.ASKED_STILL_MS - 5_001)
            runCurrent()
            assertHas(vm.line("Q1"), what)
            assertEquals(0, vm.now.waiting, what)
            advanceTimeBy(1)
            runCurrent()
            assertEquals(1, vm.now.waiting, what)
            f.repo.stop()
            runCurrent()
        }
        val note = "it is sent when the session next starts"
        val kept: Fleet.() -> Unit = { replyBody = """{"machine":"mini-1","result":{"ok":true,"error":"$note"}}""" }
        val keeps = "Its machine keeps “Yes” for shop: $note"
        after("read while the app was away, and quiet", AnswerStep.AtMachine, keeps, kept) { reconnect { advanceTimeBy(minute); ends(SessionState.Blocked) } }
        after("read while the app was away, and stopped", AnswerStep.AtMachine, keeps, kept) { reconnect { advanceTimeBy(minute); ends(status = null) } }
        after("shown by the chat", AnswerStep.Unsure, null, { refuse = { throw IllegalStateException("connection reset") } }) { outbox.arrived("s1", mapOf(outbox.messages.value.single().id to "row1")) }
        after("sent again under its id", AnswerStep.Waiting, null, { once = true; refuse = { throw IllegalStateException("connection reset") } }) {
            val id = outbox.messages.value.single().id
            refuse = null
            outbox.now(id)
            scope.runCurrent()
            assertEquals(id, outbox.messages.value.single().id)
        }
    }

    @Test
    fun whatItsMachineKeepsIsNotCalledRead() = runTest {
        val f = Fleet(this)
        f.file = board(q("Q1"))
        f.replyBody = """{"machine":"mini-1","result":{"ok":true,"error":"it is sent when the session next starts"}}"""
        val vm = f.open()
        f.rests(status = null)
        vm.sent("Q1")
        runCurrent()
        val keeps = "Its machine keeps “Yes” for shop: it is sent when the session next starts"
        assertEquals(keeps, vm.line("Q1"))
        advanceTimeBy(60 * minute)
        f.push()
        assertEquals(keeps, vm.line("Q1"))
        // Two answers would wait there side by side.
        assertTrue(vm.now.calm)
        vm.yes("Q1")
        vm.leave()
        runCurrent()
        assertEquals(1, f.replies.size)
        // Its owner stops it: it did not run for that.
        f.rests(SessionState.Stopped, null)
        assertEquals(keeps, vm.line("Q1"))
        // It starts, and gets it first.
        f.works()
        assertTrue(vm.line("Q1")!!.endsWith("and reads it at its next step"), vm.line("Q1"))
    }

    @Test
    fun oneItsChatDoesNotShowIsNotAskedAgain() = runTest {
        val f = Fleet(this)
        f.file = board(q("Q1"))
        val vm = f.open()
        vm.sent("Q1")
        advanceTimeBy(minute)
        f.rests()
        val had = vm.answer("Q1")?.at
        val m = f.outbox.messages.value.single().id
        f.outbox.unseen(m, true)
        advanceTimeBy(BoardAnswers.ASKED_STILL_MS * 2)
        f.push()
        assertEquals(AnswerStep.NotSeen, vm.answer("Q1")?.step)
        assertTrue(vm.now.calm)
        // It shows it after all: since when it has it is as it was.
        f.outbox.unseen(m, false)
        runCurrent()
        assertEquals<Any?>(AnswerStep.Sent to had, vm.answer("Q1")?.let { it.step to it.at })
        assertEquals("Q1", vm.shown)
        // Sent again instead, that counts anew.
        f.outbox.unseen(m, true)
        runCurrent()
        vm.again("Q1")
        vm.leave()
        runCurrent()
        assertEquals<Any?>(AnswerStep.Sent to f.clock(), vm.answer("Q1")?.let { it.step to it.at })
        assertEquals(false, vm.answer("Q1")?.read)
    }

    @Test
    fun aBoardThatWasAwayDoesNotAskAnAnsweredQuestionAsIfNew() = runTest {
        val f = Fleet(this)
        f.file = board(q("Q1"), q("Q2"))
        val vm = f.open()
        vm.sent("Q1")
        runCurrent()
        f.refuse = { throw IllegalStateException("connection reset") }
        vm.sent("Q2")
        runCurrent()
        f.hasBoard = false
        f.push()
        advanceTimeBy(BoardReader.WITHDRAWN_MS * 2)
        f.push()
        f.hasBoard = true
        f.push()
        assertEquals(AnswerStep.Sent, vm.answer("Q1")?.step)
        assertEquals(AnswerStep.Unsure, vm.answer("Q2")?.step)
        assertEquals(1, vm.now.waiting)
        // Off the list that came back, they were taken.
        f.writes(q("Q3"))
        assertEquals(listOf("Q3"), vm.now.items.map { it.id })
        assertNull(vm.now.notice)
    }

    private val lost = "“No” was not sent, the app was closed first: Q1?"

    private fun BoardViewModel.no(id: String) = question(id).let { pick(it, it.options[1]) }

    @Test
    fun anAppClosedWhileAnotherAnswerWasHeldStillTellsOfTheFirst() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        f.refuse = { throw IllegalStateException("connection reset") }
        vm.sent("Q1")
        runCurrent()
        assertEquals(AnswerStep.Unsure, vm.answer("Q1")?.step)
        f.refuse = null
        vm.no("Q1")
        val again = f.restart()
        assertEquals("Yes" to AnswerStep.Unsure, again.answer("Q1")?.let { it.label to it.step })
        assertEquals("The connection dropped while “Yes” was sent. It may have arrived.", again.line("Q1"))
        assertEquals(lost, again.now.notice)
        advanceTimeBy(60_000)
        assertEquals(listOf("Q1: 1"), f.replies)
        again.noticed()
        assertNull(again.now.notice)
        assertEquals("Yes", again.answer("Q1")?.label)
    }

    @Test
    fun aFullPhoneStillTellsOfWhatMayHaveArrived() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        f.refuse = { throw IllegalStateException("connection reset") }
        vm.sent("Q1")
        runCurrent()
        f.refuse = null
        f.driver.full = true
        vm.again("Q1")
        assertEquals("“Yes” may have arrived. The last try did not: it can't be kept, this phone's storage is full", vm.line("Q1"))
        vm.no("Q1")
        assertEquals("Yes" to AnswerStep.Unsure, vm.answer("Q1")?.let { it.label to it.step })
        assertEquals("“No” was not sent, this phone's storage is full: Q1?", vm.now.notice)
        // It fills up while that is held.
        f.driver.full = false
        vm.noticed()
        vm.no("Q1")
        f.driver.full = true
        vm.leave()
        runCurrent()
        assertEquals("Yes" to AnswerStep.Unsure, vm.answer("Q1")?.let { it.label to it.step })
        assertEquals("“No” was not sent, this phone's storage is full: Q1?", vm.now.notice)
        assertEquals(listOf("Q1: 1"), f.replies)
    }

    @Test
    fun aBoardThatIsTakenBackEndsWhatWaitsForIt() = runTest {
        val f = Fleet(this)
        kept(f) { it.yes("Q1") }
        f.open(start = false)
        f.online = true
        f.hasBoard = false
        f.reconnect { }
        // It may only be on its way: a session writes its board anew after a move.
        assertEquals(OutState.Waiting, f.outbox.messages.value.single().state)
        advanceTimeBy(BoardReader.WITHDRAWN_MS / 2)
        f.push()
        assertEquals(OutState.Waiting, f.outbox.messages.value.single().state)
        advanceTimeBy(BoardReader.WITHDRAWN_MS)
        runCurrent()
        // The chat says so, and has the words.
        val m = f.outbox.messages.value.single()
        assertEquals(OutState.Refused to Outbox.OVER, m.state to m.why)
        assertEquals("Q1: 1", m.text)
        f.hasBoard = true
        f.push()
        advanceTimeBy(60_000)
        assertEquals(emptyList(), f.replies)
    }

    @Test
    fun theSameQuestionAskedAnewIsAnotherOne() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        vm.yes("Q1")
        f.writes(q("Q1").replace("\"at\":100", "\"at\":200"), q("Q2"))
        advanceTimeBy(60_000)
        assertEquals(emptyList(), f.replies)
        assertEquals("“Yes” was not sent. The question has changed: Q1?", vm.now.notice)
    }

    @Test
    fun wordsThatWouldBeSentAnotherWayDoNotGo() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        vm.say(vm.question("Q1"), "make it blue")
        f.writes(q("Q1").replace("\"own_words\":\"Q1: \"", "\"own_words\":\"Q1, throw it away: \""), q("Q2"))
        advanceTimeBy(60_000)
        assertEquals(emptyList(), f.replies)
        assertEquals("“make it blue” was not sent. The answers to this have changed: Q1?", vm.now.notice)
    }

    @Test
    fun oneTheChatShowsAfterAllDoesNotGoAgain() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        f.refuse = { throw IllegalStateException("connection reset") }
        vm.yes("Q1")
        vm.leave()
        runCurrent()
        f.refuse = null
        vm.again("Q1")
        f.outbox.arrived("s1", mapOf(f.outbox.messages.value.single().id to "row1"))
        runCurrent()
        assertEquals(AnswerStep.Sent, vm.answer("Q1")?.step)
        advanceTimeBy(60_000)
        assertEquals(listOf("Q1: 1"), f.replies)
    }

    @Test
    fun withoutTheConnectionNoListIsTheNewest() = runTest {
        val f = Fleet(this)
        f.open()
        assertNotNull(f.boards.reader.current("j1"))
        f.repo.stop()
        runCurrent()
        assertNull(f.boards.reader.current("j1"))
    }

    @Test
    fun aScreenMadeAnewShowsTheQuestionItShowed() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        vm.select("Q3")
        val again = f.restart()
        assertEquals("Q1", again.shown)
        again.restore("Q3")
        assertEquals("Q3", again.shown)
        // Only then: not when the screen is turned.
        again.select("Q2")
        again.restore("Q3")
        assertEquals("Q2", again.shown)
        // Also before there is a list.
        val g = Fleet(this)
        val first = g.open(start = false)
        first.restore("Q2")
        g.repo.start()
        runCurrent()
        assertEquals("Q2", first.shown)
    }

    /** What the app does as it is opened and left. */
    private fun presence(f: Fleet, extra: ExtraTime? = null) = Presence(f.repo, f.outbox, f.boards, f.scope.backgroundScope, extra)

    /** An answer to a session that waits, given on an assistant's page, goes with them too. */
    @Test
    fun leavingTheAppSendsWhatWasAnsweredToASession() = runTest {
        val f = Fleet(this)
        val session = FleetSession(machine = "mini", sessionId = "s1", needsYou = NeedsYou(what = "Look", since = 1))
        val state = MutableStateFlow(SessionsState(Snapshot(sessions = listOf(session)), Link.Live))
        val needs = NeedAnswers(state, DraftStore(testDriver(), backgroundScope), backgroundScope) { null }
        needs.give(session, "shop", NeedRead(Need.Flag(1), "t", options = listOf(DONE)), picked = DONE)
        assertEquals(GivenStep.Holding, needs.state.value.single().step)
        Presence(f.repo, f.outbox, f.boards, f.scope.backgroundScope, needs = needs).left()
        assertEquals(GivenStep.Going, needs.state.value.single().step)
    }

    @Test
    fun leavingTheAppSendsWhatWasJustAnswered() = runTest {
        val f = Fleet(this)
        val asked = mutableListOf<String>()
        val app = presence(f) { asked += "asked"; { asked += "ended" } }
        app.opened()
        val vm = f.open(start = false)
        vm.yes("Q1")
        app.left()
        assertEquals(listOf("asked"), asked, "before the system can stop the app")
        runCurrent()
        assertEquals(listOf("Q1: 1"), f.replies)
        // It has gone: nothing is kept open any longer.
        assertEquals(Link.Idle, f.repo.state.value.link)
        assertEquals(listOf("asked", "ended"), asked)
        // Nothing to send: at once, as ever.
        app.opened()
        runCurrent()
        app.left()
        assertEquals(Link.Idle, f.repo.state.value.link)
        assertEquals(2, asked.size)
    }

    @Test
    fun leavingTheAppWaitsOnlySoLongAndTheNextStartSaysSo() = runTest {
        val f = Fleet(this)
        val app = presence(f)
        app.opened()
        val vm = f.open(start = false)
        // The newest list can't be had, so the answer may not go.
        f.fileStatus = HttpStatusCode.ServiceUnavailable
        f.writes(q("Q1"), q("Q2"), q("Q9"))
        vm.yes("Q1")
        app.left()
        advanceTimeBy(Presence.LINGER_MS - 100)
        assertEquals(Link.Live, f.repo.state.value.link)
        advanceTimeBy(200)
        assertEquals(Link.Idle, f.repo.state.value.link)
        assertEquals(emptyList(), f.replies)
        val again = f.restart()
        assertEquals("Q1", again.now.waitingElsewhere?.id)
        assertTrue(again.line("Q1")!!.startsWith("“Yes” is kept on this phone and goes to shop once"), again.line("Q1"))
        f.fileStatus = HttpStatusCode.OK
        presence(f).opened()
        advanceTimeBy(60_000)
        assertEquals(listOf("Q1: 1"), f.replies)
        assertNull(again.now.waitingElsewhere)
    }

    @Test
    fun aTurnedPhoneKeepsWhatCanBeTakenBackAndTheStream() = runTest {
        val f = Fleet(this)
        val app = presence(f)
        app.opened()
        val vm = f.open(start = false)
        vm.yes("Q1")
        app.left(returning = true)
        app.opened()
        runCurrent()
        assertEquals(AnswerStep.Holding, vm.answer("Q1")?.step)
        // Left and opened again at once, with one on its way: it isn't cut off.
        app.left()
        app.opened()
        advanceTimeBy(Presence.LINGER_MS * 2)
        assertEquals(Link.Live, f.repo.state.value.link)
        assertEquals(listOf("Q1: 1"), f.replies)
    }

    private fun managing(vararg ids: String) = """{"v":1,"title":"shop","manages":[${ids.joinToString(",") { "\"$it\"" }}],"questions":[${q("Q1")},${q("Q2")}]}"""

    /** The prompt that [vm] shows was read, and is allowed. */
    private fun TestScope.allow(f: Fleet, vm: BoardViewModel): Boolean {
        val at = vm.now.current!!.prompt!!
        val x = at.prompts.first!!
        f.prompts.shown(at.session.sessionId, x.id, x.digest, this)
        f.prompts.saw(at.session.sessionId, x.id, x.digest, listOf(1L), listOf(1L))
        advanceTimeBy(Prompts.SETTLE_MS + 1)
        return f.prompts.allow(at.session.sessionId, x.id, x.digest).also { runCurrent() }
    }

    @Test
    fun aSessionThatStandsStillComesFirst() = runTest {
        val f = Fleet(this)
        f.file = managing("a", "b", "old-c", "d", "s1")
        f.standing = mapOf("a" to listOf("p1" to 90L), "b" to listOf("p2" to 10L), "c" to listOf("p3" to 50L), "d" to listOf("p4" to 1L), "e" to listOf("p5" to 1L))
        // Under another id; of another profile; and one that it doesn't look after.
        f.otherIds = mapOf("c" to listOf("old-c"))
        f.profileOf = mapOf("d" to "claude-work")
        // The oldest is the last to say what it asks.
        f.slow = "b"
        val vm = f.open()
        advanceTimeBy(301)
        assertEquals(listOf("prompt:b", "prompt:c", "prompt:a", "Q1", "Q2"), vm.now.items.map { it.id }, "the oldest first")
        assertEquals("prompt:b", vm.shown)
        assertEquals(5, vm.now.waiting)
        assertTrue(allow(f, vm))
        assertEquals("""b {"id":"p2","digest":"p2","decision":"allow"}""", f.log.last())
        assertEquals("prompt:c", vm.shown, "the next in line")
        assertEquals("b", vm.now.taken!!.session.name)
        assertEquals(4, vm.now.waiting)
        // Also where one before it still waits.
        f.standing = mapOf("a" to listOf("p1" to 90L), "b" to listOf("p6" to 10L), "c" to listOf("p3" to 50L))
        f.push()
        advanceTimeBy(301)
        assertEquals(listOf("prompt:b", "prompt:c", "prompt:a", "Q1", "Q2"), vm.now.items.map { it.id })
        assertEquals("prompt:c", vm.shown)
        assertTrue(allow(f, vm))
        assertEquals("prompt:a", vm.shown)
        assertTrue(f.log.none { it.startsWith("s1 ") }, "not through the session of the board")
    }

    @Test
    fun aQuestionThatComesUpWhereAPromptStoodIsNotAnsweredByThatFinger() = runTest {
        val f = Fleet(this)
        f.hurried = true
        f.file = managing("a")
        f.standing = mapOf("a" to listOf("p1" to 1L))
        val vm = f.open()
        advanceTimeBy(10_000)
        assertTrue(allow(f, vm))
        assertEquals("Q1", vm.shown)
        assertTrue(!vm.yes("Q1"))
        advanceTimeBy(BoardViewModel.SETTLE_MS)
        assertTrue(vm.yes("Q1"))
    }

    @Test
    fun oldWordsDontKeepTheNextOneBack() = runTest {
        val f = Fleet(this)
        f.file = managing("a", "b")
        f.standing = mapOf("a" to listOf("p1" to 1L), "b" to listOf("p2" to 2L))
        f.drafts.update(DraftKeys.prompt("a"), dev.pooltime.core.drafts.Draft("""{"id":"p0","words":"why?"}"""))
        val vm = f.open()
        assertEquals("prompt:a", vm.shown)
        assertTrue(allow(f, vm))
        f.standing = mapOf("a" to emptyList(), "b" to listOf("p2" to 2L))
        f.push()
        assertEquals("prompt:b", vm.shown)
        // The words are further down, and there to be picked.
        assertEquals(listOf("prompt:b", "Q1", "Q2", "prompt:a"), vm.now.items.map { it.id })
        vm.select("prompt:a")
        assertEquals("why?", vm.now.current!!.prompt!!.prompts.left!!.words)
        f.push()
        assertEquals("prompt:a", vm.shown)
    }

    @Test
    fun underAnotherScreenItKnowsNoneOfTheCalls() = runTest {
        val f = Fleet(this)
        f.file = managing("a", "b", "c")
        f.standing = mapOf("a" to listOf("p1" to 1L), "b" to listOf("p2" to 2L))
        val vm = f.open()
        vm.select("prompt:b")
        // Made anew, folded say: the new one is there before the old one goes.
        vm.screenShown()
        vm.screenLeft()
        advanceTimeBy(Prompts.LEAVE_MS + 1)
        assertEquals(listOf(1, 1), vm.now.items.mapNotNull { it.prompt?.prompts?.items?.size })
        vm.screenLeft()
        advanceTimeBy(Prompts.LEAVE_MS + 1)
        assertEquals(listOf(0, 0), vm.now.items.mapNotNull { it.prompt?.prompts?.items?.size })
        assertEquals(4, vm.now.waiting, "they still count")
        f.standing = mapOf("a" to listOf("p1" to 1L, "p3" to 3L), "b" to listOf("p2" to 2L), "c" to listOf("p4" to 4L))
        f.push()
        assertTrue(listOf("a", "b", "c").all { f.prompts.of(it).value.items.isEmpty() }, "nor is a new one read")
        vm.screenShown()
        runCurrent()
        assertEquals(listOf(2, 1, 1), vm.now.items.mapNotNull { it.prompt?.prompts?.items?.size })
        assertEquals("prompt:b", vm.shown)
    }

    /** A phone's main thread: what is resumed on it runs at once, and what comes from elsewhere waits while a [frame] is made. */
    @OptIn(InternalCoroutinesApi::class)
    private class MainThread(private val later: TestDispatcher) : MainCoroutineDispatcher(), Delay by later {
        private var here = false
        private var frame = false
        private val waiting = ArrayDeque<Runnable>()
        override val immediate = object : MainCoroutineDispatcher() {
            override val immediate get() = this
            override fun isDispatchNeeded(context: CoroutineContext) = !here
            override fun dispatch(context: CoroutineContext, block: Runnable) = this@MainThread.dispatch(context, block)
        }

        override fun dispatch(context: CoroutineContext, block: Runnable) {
            if (frame) waiting += block else later.dispatch(context, Runnable { on { block.run() } })
        }

        fun <T> on(block: () -> T): T {
            val was = here
            here = true
            try {
                return block()
            } finally {
                here = was
            }
        }

        suspend fun frame(block: suspend () -> Unit) {
            frame = true
            block()
            frame = false
            while (waiting.isNotEmpty()) waiting.removeFirst().let { on { it.run() } }
        }
    }

    /** Regression: a fleet that changed while the screen was being made crashed the app as it came up. */
    @Test
    fun theSessionsItLooksAfterMayChangeWhileItsScreenComesUp() = runTest {
        val f = Fleet(this)
        f.file = managing("a", "b", "c", "d", "e")
        f.standing = listOf("a", "b", "c").associateWith { listOf("p-$it" to 1L) }
        // The list is on this device already.
        f.close(f.open())
        val main = MainThread(StandardTestDispatcher(testScheduler))
        Dispatchers.setMain(main)
        f.promptsOn(main)
        lateinit var vm: BoardViewModel
        main.frame {
            vm = main.on { BoardViewModel("s1", f.repo, f.boards, f.clock, prompts = f.prompts) }
            f.standing = listOf("b", "d", "e").associateWith { listOf("p-$it" to 1L) }
            f.push()
            main.on { vm.screenShown() }
        }
        runCurrent()
        fun read() = listOf("a", "b", "c", "d", "e").filter { f.prompts.of(it).value.items.isNotEmpty() }
        assertEquals(listOf("prompt:b", "prompt:d", "prompt:e"), vm.now.items.map { it.id }.filter { it.startsWith("prompt:") })
        assertEquals(listOf("b", "d", "e"), read())
        main.on { vm.screenLeft() }
        advanceTimeBy(Prompts.LEAVE_MS + 1)
        assertEquals(emptyList(), read(), "nothing of them stays in memory")
        main.on { vm.screenShown() }
        runCurrent()
        assertEquals(listOf("b", "d", "e"), read())
        f.close(vm)
        advanceTimeBy(Prompts.LEAVE_MS + 1)
        assertEquals(emptyList(), read())
    }

    @Test
    fun aPromptThatComesDoesntTakeTheQuestionShown() = runTest {
        val f = Fleet(this)
        f.file = managing("a")
        val vm = f.open()
        vm.select("Q2")
        f.standing = mapOf("a" to listOf("p1" to 1L))
        f.push()
        assertEquals("Q2", vm.shown)
        assertEquals("prompt:a", vm.now.items.first().id)
        // Seen, and answered there: it stays while it is on screen, and doesn't count.
        vm.select("prompt:a")
        f.prompts.shown("a", "p1", "p1", this)
        f.standing = emptyMap()
        f.push()
        assertEquals(Stand.PromptOver, vm.now.items.firstOrNull { it.id == "prompt:a" }?.stand ?: Stand.PromptOver)
        assertEquals(2, vm.now.waiting)
        // Its screen gone, nothing of it is kept.
        f.close(vm)
        advanceTimeBy(Prompts.LEAVE_MS + 1)
        assertTrue(f.prompts.of("a").value.items.isEmpty())
    }

    /** A question of the dialog that session `a1` has open. */
    private fun asked(id: String, text: String = "$id?", yes: String = "It goes out today", state: String = "open") =
        """{"id":"$id","text":"$text","at":100,"state":"$state","from":{"name":"Shop: cards","session":"a1"},"options":[{"label":"Yes","send":"$id: 1","description":"$yes"},{"label":"No","send":"$id: 2"}],"own_words":"$id: "}"""

    private fun BoardViewModel.says(id: String) = standLine(now.items.first { it.id == id }, "shop", 0) { 0 }

    @Test
    fun anAnswerGoesStraightToTheSessionThatAskedWhateverTheBoardsOwnDoes() = runTest {
        for (what in listOf("busy", "asks itself", "its machine is away")) {
            val f = Fleet(this)
            f.asks(asked("Q1"), q("Q2"))
            val vm = f.open()
            when (what) {
                "busy" -> f.works()
                "asks itself" -> { f.hook = "t9"; f.push() }
                else -> { f.online = false; f.push() }
            }
            assertTrue(!vm.now.offline, what)
            assertTrue(vm.yes("Q1"), what)
            assertEquals("“Yes” goes to Shop: cards in 5 s", standLine(vm.now.items.first { it.id == "Q1" }, "shop", vm.answer("Q1")!!.at - 5_000), what)
            advanceTimeBy(5_100)
            runCurrent()
            assertEquals(listOf("a1 Yes"), f.log.filter { "file" !in it }, what)
            val body = FleetJson.parseToJsonElement(f.bodies.single()).jsonObject
            assertEquals("\"t1\"", body["dialog"].toString(), what)
            assertEquals("""[{"question":"Q1?","picked":["Yes"]}]""", body["answers"].toString(), what)
            assertEquals("""[{"question":"Q1?","options":[{"label":"Yes","description":"It goes out today"},{"label":"No"}]}]""", body["shown"].toString(), what)
            assertTrue(body["send_id"] != null, what)
            assertEquals(AnswerStep.Sent, vm.answer("Q1")?.step, what)
            assertTrue(vm.says("Q1")!!.startsWith("Shop: cards has “Yes” since"), vm.says("Q1"))
            // The board lists it until its session comes round, and nobody is asked again.
            f.online = true
            f.hook = null
            f.rests()
            advanceTimeBy(3_600_000)
            f.push()
            assertEquals(Stand.OnItsWay, vm.now.items.first { it.id == "Q1" }.stand, what)
            // Nor when it comes back with it under another number.
            f.file = f.dialogBoard("t1", asked("Q7", text = "Q1?"), q("Q2"))
            f.push()
            assertEquals(listOf("Q2"), vm.now.asks.map { it.id }, what)
            assertEquals(1, f.replies.size, what)
            // The same words in another dialog are another question.
            f.file = f.dialogBoard("t2", asked("Q7", text = "Q1?"), q("Q2"))
            f.push()
            assertEquals(listOf("Q7", "Q2"), vm.now.asks.map { it.id }, what)
            Dispatchers.resetMain()
        }
    }

    @Test
    fun whatTheAskerDoesNotTakeGoesThroughTheBoardOnce() = runTest {
        val f = Fleet(this)
        f.asks(asked("Q1"))
        f.notAsShown = true
        val vm = f.open()
        vm.yes("Q1")
        vm.leave()
        f.refuse = { throw IllegalStateException("cut off") }
        runCurrent()
        assertEquals(listOf("a1 Yes", "s1 Q1: 1"), f.log.filter { "file" !in it })
        val ids = f.bodies.map { FleetJson.parseToJsonElement(it).jsonObject["send_id"].toString() }
        assertEquals(2, ids.toSet().size, "one id never stands for both")
        f.refuse = null
        advanceTimeBy(600_000)
        assertEquals(1, f.log.count { it.startsWith("a1 ") })
    }

    @Test
    fun anAnswerThatGoesThroughTheBoardSaysSo() = runTest {
        val f = Fleet(this)
        f.asks(asked("Q1"))
        f.notAsShown = true
        val vm = f.open()
        f.online = false
        f.push()
        vm.yes("Q1")
        vm.leave()
        runCurrent()
        assertEquals("Shop: cards didn't take “Yes” directly, so it goes through shop once mini-1 is back", vm.says("Q1"))
        f.online = true
        f.push()
        assertEquals(listOf("a1 Yes", "s1 Q1: 1"), f.log.filter { "file" !in it })
        assertTrue(vm.says("Q1")!!.startsWith("shop has “Yes” since"))
    }

    @Test
    fun whatMayHaveArrivedNeverGoesThroughTheBoard() = runTest {
        val f = Fleet(this)
        f.asks(asked("Q1"))
        val vm = f.open()
        f.askerRefuses = { throw IllegalStateException("cut off") }
        vm.yes("Q1")
        vm.leave()
        runCurrent()
        assertTrue(vm.answer("Q1")!!.maybe)
        // The server is an older one by now.
        f.straight = false
        f.push()
        advanceTimeBy(600_000)
        assertEquals(AnswerStep.Unsure, vm.answer("Q1")?.step)
        vm.again("Q1")
        vm.leave()
        advanceTimeBy(600_000)
        assertTrue(f.log.none { it.startsWith("s1 ") }, "${f.log}")
        // It says what it is again, and the same answer goes the same way.
        f.straight = true
        f.askerRefuses = null
        f.push()
        vm.again("Q1")
        vm.leave()
        advanceTimeBy(60_000)
        runCurrent()
        assertEquals(AnswerStep.Sent, vm.answer("Q1")?.step)
    }

    @Test
    fun aDialogGetsAllItsAnswersAsOne() = runTest {
        val f = Fleet(this)
        f.asks(asked("Q1"), asked("Q2"), asked("Q3"), q("Q9"))
        val vm = f.open()
        vm.yes("Q1")
        vm.leave()
        runCurrent()
        assertEquals("“Yes” is kept on this phone and goes to Shop: cards once you've answered its other 2 questions", vm.says("Q1"))
        vm.say(vm.question("Q3"), "in green")
        vm.leave()
        runCurrent()
        assertEquals("“Yes” is kept on this phone and goes to Shop: cards once you've answered its other question", vm.says("Q1"))
        assertEquals("Q9", vm.shown, "the next one in line")
        // Taken back while it waits, and after the app was closed.
        val again = f.restart()
        again.takeBack("Q1")
        assertEquals("Q1", again.shown)
        assertNull(again.answer("Q1"))
        again.pick(again.question("Q1"), again.question("Q1").options[1])
        again.yes("Q2")
        runCurrent()
        assertEquals(emptyList(), f.replies)
        assertEquals("“No” is kept on this phone and goes to Shop: cards with your other answer", again.says("Q1"))
        again.leave()
        runCurrent()
        val body = FleetJson.parseToJsonElement(f.bodies.single()).jsonObject
        assertEquals("""[{"question":"Q1?","picked":["No"]},{"question":"Q2?","picked":["Yes"]},{"question":"Q3?","picked":[],"words":"in green"}]""", body["answers"].toString())
        assertEquals(listOf(AnswerStep.Sent, AnswerStep.Sent, AnswerStep.Sent), listOf("Q1", "Q2", "Q3").map { again.answer(it)?.step })
        assertEquals(listOf("Q9"), again.now.asks.map { it.id })
        assertEquals(1, f.replies.size)
    }

    @Test
    fun whatWasAnsweredElsewhereGoesThroughTheBoard() = runTest {
        val f = Fleet(this)
        f.asks(asked("Q1"), asked("Q2"))
        val vm = f.open()
        vm.yes("Q1")
        vm.leave()
        runCurrent()
        assertEquals(emptyList(), f.replies)
        f.file = f.dialogBoard("t1", asked("Q1"), asked("Q2", state = "kept"))
        f.push()
        assertEquals(listOf("s1 Q1: 1"), f.log.filter { "file" !in it })
    }

    @Test
    fun aDialogOfWhichOneQuestionChangedIsAnsweredAnew() = runTest {
        val f = Fleet(this)
        f.asks(asked("Q1"), asked("Q2"))
        f.askerOnline = false
        val vm = f.open()
        vm.yes("Q1")
        vm.yes("Q2")
        vm.leave()
        runCurrent()
        assertEquals("“Yes” is kept on this phone and goes to Shop: cards once mini-2 is back", vm.says("Q1"))
        assertEquals(1, f.outbox.messages.value.size)
        f.file = f.dialogBoard("t1", asked("Q1"), asked("Q2", yes = "It deletes the shop"))
        f.push()
        // What they saw when they answered is what counts.
        assertEquals("“Yes” was not sent. The answers to this have changed: Q2?", vm.now.notice)
        assertEquals(listOf("Q2"), vm.now.asks.map { it.id })
        assertEquals("“Yes” is kept on this phone and goes to Shop: cards once you've answered its other question", vm.says("Q1"))
        f.askerOnline = true
        f.push()
        advanceTimeBy(60_000)
        assertEquals(emptyList(), f.replies)
        vm.yes("Q2")
        vm.leave()
        runCurrent()
        assertTrue("It deletes the shop" in f.bodies.single())
    }

    @Test
    fun withoutAWayStraightItGoesAsItAlwaysDid() = runTest {
        val ways = mapOf<String, Fleet.() -> Unit>(
            "an older server" to { straight = false },
            "another profile" to { askerProfile = "work" },
            "a profile nobody knows" to { profile = null; askerProfile = null },
            "no such session" to { askers = false },
            "two dialogs" to { file = file.replace("\"covers\":[", "\"covers\":[{\"session\":\"a1\",\"dialog\":\"t0\"},") },
            "no dialog" to { file = file.replace("\"dialog\"", "\"needs\"") },
            "a reply that says more than its label" to { file = file.replace("\"send\":\"Q1: 2\"", "\"send\":\"Q1: delete it\"") },
        )
        for ((what, way) in ways) {
            val f = Fleet(this)
            f.asks(asked("Q1"))
            f.way()
            val vm = f.open()
            vm.yes("Q1")
            vm.leave()
            runCurrent()
            assertEquals(listOf("s1 Q1: 1"), f.log.filter { "file" !in it }, what)
            assertTrue("shown" !in f.bodies.single(), what)
            Dispatchers.resetMain()
        }
    }

    @Test
    fun aQuestionWithAHiddenPartSaysSo() = runTest {
        val f = Fleet(this)
        f.asks(asked("Q1", text = "Use token=•••?"), asked("Q2", yes = "with •••"), asked("Q3"))
        val vm = f.open()
        assertEquals(listOf("••• hides what looks like a key or password", "••• hides what looks like a key or password", null), listOf("Q1", "Q2", "Q3").map { hiddenLine(vm.question(it)) })
    }

    /** What was sent, and to whom. */
    private val Fleet.sent get() = log.filter { "file" !in it }

    private fun BoardViewModel.steps(vararg ids: String) = ids.map { answer(it)?.step }

    /** Both questions of the dialog are answered, and the answers have left. */
    private fun TestScope.bothAnswered(vm: BoardViewModel) {
        vm.yes("Q1")
        vm.yes("Q2")
        vm.leave()
        runCurrent()
    }

    /** The board no longer says which dialog it is, or names two. */
    private val unnamed = mapOf<String, (String) -> String>(
        "none" to { it.replace("\"covers\"", "\"was\"") },
        "two" to { it.replace("\"covers\":[", "\"covers\":[{\"session\":\"a1\",\"dialog\":\"t0\"},") },
    )

    @Test
    fun sentAgainThroughTheBoardItIsOnlyThatAnswer() = runTest {
        val f = Fleet(this)
        f.asks(asked("Q1"), asked("Q2"))
        f.movedOn = true
        val vm = f.open()
        bothAnswered(vm)
        assertEquals(listOf(AnswerStep.Failed, AnswerStep.Failed), vm.steps("Q1", "Q2"))
        f.file = unnamed.getValue("none")(f.file)
        f.push()
        assertEquals(1, f.replies.size)
        f.movedOn = false
        vm.again("Q1")
        vm.leave()
        advanceTimeBy(60_000)
        assertEquals("s1 Q1: 1", f.sent.last())
        assertEquals(2, f.sent.size, "${f.sent}")
        assertEquals(listOf(AnswerStep.Sent, AnswerStep.Failed), vm.steps("Q1", "Q2"))
        vm.again("Q2")
        vm.leave()
        advanceTimeBy(60_000)
        assertEquals("s1 Q2: 1", f.sent.last())
        assertEquals(3, f.sent.size, "${f.sent}")
    }

    @Test
    fun aDialogTheBoardNoLongerNamesIsAnsweredThroughTheBoard() = runTest {
        for ((what, lose) in unnamed) for (held in listOf(false, true)) {
            val f = Fleet(this)
            f.asks(asked("Q1"), asked("Q2"))
            val vm = f.open()
            vm.yes("Q1")
            if (!held) vm.leave()
            runCurrent()
            f.file = lose(f.file)
            f.push()
            vm.leave()
            advanceTimeBy(60_000)
            assertEquals(listOf("s1 Q1: 1"), f.sent, "$what, held: $held")
            vm.yes("Q2")
            vm.leave()
            advanceTimeBy(60_000)
            assertEquals(listOf("s1 Q1: 1", "s1 Q2: 1"), f.sent, "$what, held: $held")
            assertEquals(listOf(AnswerStep.Sent, AnswerStep.Sent), vm.steps("Q1", "Q2"))
            Dispatchers.resetMain()
        }
    }

    /** Both answers may have arrived, and no server takes them straight any more. */
    private suspend fun TestScope.bothUnsure(f: Fleet): BoardViewModel {
        f.asks(asked("Q1"), asked("Q2"))
        val vm = f.open()
        f.askerRefuses = { throw IllegalStateException("cut off") }
        bothAnswered(vm)
        f.straight = false
        f.push()
        advanceTimeBy(600_000)
        assertEquals(listOf(AnswerStep.Unsure, AnswerStep.Unsure), vm.steps("Q1", "Q2"))
        f.askerRefuses = null
        return vm
    }

    @Test
    fun whatWentWithOneThatIsSentAgainMayStillHaveArrived() = runTest {
        val f = Fleet(this)
        val vm = bothUnsure(f)
        vm.again("Q1")
        vm.leave()
        advanceTimeBy(600_000)
        assertTrue(f.sent.none { it.startsWith("s1 ") }, "${f.sent}")
        assertEquals(listOf(AnswerStep.Unsure, AnswerStep.Unsure), vm.steps("Q1", "Q2"))
    }

    @Test
    fun anotherAnswerThanOneThatMayHaveArrivedTakesNoOtherWay() = runTest {
        val f = Fleet(this)
        val vm = bothUnsure(f)
        vm.no("Q1")
        vm.leave()
        advanceTimeBy(600_000)
        assertTrue(f.sent.none { it.startsWith("s1 ") }, "${f.sent}")
        assertEquals(AnswerStep.Unsure to "Yes", vm.answer("Q1")?.let { it.step to it.label })
        assertEquals("“No” was not sent, your answer before it may have arrived: Q1?", vm.now.notice)
    }

    @Test
    fun takenBackWhileItWaitsItMayStillHaveArrived() = runTest {
        for (other in listOf(false, true)) {
            val f = Fleet(this)
            val vm = bothUnsure(f)
            // Nothing of the two is kept to send any more.
            vm.again("Q1")
            vm.leave()
            advanceTimeBy(60_000)
            f.straight = true
            f.push()
            // It waits for Q2, which is open.
            if (other) vm.no("Q1") else vm.again("Q1")
            vm.leave()
            runCurrent()
            assertEquals(true, vm.answer("Q1")?.rest)
            vm.takeBack("Q1")
            runCurrent()
            assertEquals(Triple(AnswerStep.Unsure, "Yes", false), vm.answer("Q1")?.let { Triple(it.step, it.label, it.rest) })
            Dispatchers.resetMain()
        }
    }

    @Test
    fun oneSnapshotWithoutTheAskerChangesNothing() = runTest {
        val f = Fleet(this)
        f.asks(asked("Q1"), asked("Q2"))
        val vm = f.open()
        vm.yes("Q1")
        vm.leave()
        runCurrent()
        f.askers = false
        f.push()
        advanceTimeBy(1_000)
        f.askers = true
        f.push()
        advanceTimeBy(600_000)
        assertEquals(emptyList(), f.sent)
        vm.yes("Q2")
        vm.leave()
        runCurrent()
        assertEquals(listOf("a1 Q1? Yes\nQ2? Yes"), f.sent)
    }

    @Test
    fun oneThatWentThroughTheBoardTakesTheOthersAlong() = runTest {
        val f = Fleet(this)
        f.asks(asked("Q1"), asked("Q2"))
        val vm = f.open()
        vm.yes("Q1")
        vm.leave()
        f.askers = false
        f.push()
        advanceTimeBy(10_000)
        runCurrent()
        assertEquals(listOf("s1 Q1: 1"), f.sent)
        f.askers = true
        f.push()
        vm.yes("Q2")
        vm.leave()
        advanceTimeBy(10_000)
        runCurrent()
        assertEquals(listOf("s1 Q1: 1", "s1 Q2: 1"), f.sent)
    }

    @Test
    fun whatWaitsForTheOthersIsFollowedWithoutTheScreen() = runTest {
        for (restart in listOf(false, true)) {
            val f = Fleet(this)
            f.asks(asked("Q1"), asked("Q2"))
            f.other = board(q("B1"))
            val vm = f.open()
            vm.yes("Q1")
            f.close(vm)
            if (restart) f.restart("s2")
            runCurrent()
            f.file = f.dialogBoard("t1", asked("Q1"), asked("Q2", state = "kept"))
            f.push()
            assertEquals(listOf("s1 Q1: 1"), f.sent, "restart: $restart")
            Dispatchers.resetMain()
        }
    }

    @Test
    fun anAppKilledAsItSentKnowsThatItDid() = runTest {
        val f = Fleet(this)
        f.asks(asked("Q1"), asked("Q2"))
        val vm = f.open()
        vm.yes("Q1")
        vm.yes("Q2")
        runCurrent()
        val before = f.drafts.load(DraftKeys.board("j1"))
        vm.leave()
        runCurrent()
        assertEquals(1, f.sent.size)
        // What became of them was not written.
        f.drafts.update(DraftKeys.board("j1"), before)
        val again = f.restart()
        advanceTimeBy(60_000)
        assertEquals(listOf(AnswerStep.Sent, AnswerStep.Sent), again.steps("Q1", "Q2"))
        assertEquals(listOf(false, false), listOf("Q1", "Q2").map { again.answer(it)!!.rest })
        assertEquals(1, f.sent.size)
    }

    @Test
    fun aQuestionUnderAnotherNumberKeepsItsAnswer() = runTest {
        for (what in listOf("on its way", "may have arrived", "waits for the other", "waits for its machine")) {
            val f = Fleet(this)
            f.asks(asked("Q1"), asked("Q2"))
            val vm = f.open()
            when (what) {
                "on its way" -> f.askerRefuses = { delay(5_000); throw IllegalStateException("cut off") }
                "may have arrived" -> f.askerRefuses = { throw IllegalStateException("cut off") }
                "waits for its machine" -> { f.askerOnline = false; f.push() }
            }
            vm.yes("Q1")
            if (what != "waits for the other") vm.no("Q2")
            vm.leave()
            runCurrent()
            f.askerRefuses = null
            // Each has the other's number now.
            f.file = f.dialogBoard("t1", asked("Q2", text = "Q1?"), asked("Q1", text = "Q2?"))
            f.push()
            assertEquals("Yes", vm.answer("Q2")?.label, what)
            assertNull(vm.now.notice, what)
            if (what == "waits for the other") {
                assertEquals(listOf("Q1"), vm.now.asks.map { it.id })
                vm.no("Q1")
                vm.leave()
            } else {
                assertEquals("No", vm.answer("Q1")?.label, what)
                assertEquals(emptyList(), vm.now.asks.map { it.id }, what)
            }
            f.askerOnline = true
            f.push()
            advanceTimeBy(120_000)
            runCurrent()
            assertEquals(listOf(AnswerStep.Sent, AnswerStep.Sent), vm.steps("Q1", "Q2"), what)
            assertTrue(f.sent.all { it == "a1 Q1? Yes\nQ2? No" }, "$what: ${f.sent}")
            Dispatchers.resetMain()
        }
    }

    @Test
    fun whatTheAskerTookIsAskedOnNoBoardAgain() = runTest {
        for (restart in listOf(false, true)) {
            val f = Fleet(this)
            f.asks(asked("Q1"))
            f.other = f.dialogBoard("t1", asked("Q4", text = "Q1?"), q("B1"))
            val vm = f.open()
            vm.yes("Q1")
            vm.leave()
            runCurrent()
            // Its own board has dropped it.
            f.writes(q("Q9"))
            assertEquals(listOf("Q9"), vm.now.items.map { it.id })
            val second = if (restart) f.restart("s2") else f.open(start = false, session = "s2")
            runCurrent()
            assertEquals(listOf("B1"), second.now.asks.map { it.id }, "restart: $restart")
            assertTrue(second.says("Q4")!!.startsWith("Shop: cards has “Yes” since"), second.says("Q4"))
            // It comes back there too.
            f.file = f.dialogBoard("t1", asked("Q1"), q("Q9"))
            f.push()
            if (!restart) assertEquals(listOf("Q9"), vm.now.asks.map { it.id })
            // Another dialog asks anew.
            f.other = f.dialogBoard("t2", asked("Q4", text = "Q1?"), q("B1"))
            f.push()
            assertEquals(listOf("Q4", "B1"), second.now.asks.map { it.id })
            Dispatchers.resetMain()
        }
    }

    @Test
    fun aLineNamesTheSessionThatHasTheAnswer() = runTest {
        val f = Fleet(this)
        f.asks(asked("Q1"))
        f.askerNote = "it is asleep"
        val vm = f.open()
        vm.yes("Q1")
        vm.leave()
        runCurrent()
        assertEquals("Its machine keeps “Yes” for Shop: cards: it is asleep", vm.says("Q1"))
        val item = vm.now.items.first { it.id == "Q1" }
        assertEquals("Shop: cards took “Yes”, but its chat doesn't show it", standLine(item.copy(answer = item.answer!!.copy(step = AnswerStep.NotSeen)), "shop", 0) { 0 })
    }

    @Test
    fun sentAgainStraightItIsAnotherAnswerThanTheBoards() = runTest {
        val f = Fleet(this)
        f.asks(asked("Q1"))
        f.straight = false
        val vm = f.open()
        vm.yes("Q1")
        vm.leave()
        runCurrent()
        assertEquals(listOf("s1 Q1: 1"), f.sent)
        f.outbox.unseen(f.outbox.messages.value.single().id, true)
        f.straight = true
        f.push()
        assertEquals(AnswerStep.NotSeen, vm.answer("Q1")?.step)
        vm.again("Q1")
        vm.leave()
        advanceTimeBy(60_000)
        assertEquals(listOf("s1 Q1: 1", "a1 Yes"), f.sent)
        assertTrue(vm.says("Q1")!!.startsWith("Shop: cards has “Yes” since"), vm.says("Q1"))
    }

    @Test
    fun whatTheAskerTookIsNotOfferedToGoAgain() = runTest {
        val f = Fleet(this)
        f.asks(asked("Q1"))
        val vm = f.open()
        vm.yes("Q1")
        vm.leave()
        runCurrent()
        f.outbox.unseen(f.outbox.messages.value.single().id, true)
        runCurrent()
        assertEquals(AnswerStep.NotSeen to false, vm.answer("Q1")?.let { it.step to it.mayGoAgain })
    }

    @Test
    fun aHeldAnswerStaysWithItsQuestionWhenTwoSwapNumbers() = runTest {
        val f = Fleet(this)
        f.asks(asked("Q1"), asked("Q2"))
        val vm = f.open()
        vm.yes("Q1")
        vm.no("Q2")
        runCurrent()
        f.file = f.dialogBoard("t1", asked("Q2", text = "Q1?"), asked("Q1", text = "Q2?"))
        f.push()
        assertEquals(listOf("Yes" to AnswerStep.Waiting, "No" to AnswerStep.Holding), listOf("Q2", "Q1").map { vm.answer(it)!!.let { a -> a.label to a.step } })
        assertNull(vm.now.notice)
        advanceTimeBy(10_000)
        assertEquals(listOf("a1 Q1? Yes\nQ2? No"), f.sent)
    }

    @Test
    fun undoneOrTakenBackUnderAnotherNumberItIsStillThatQuestion() = runTest {
        val f = Fleet(this)
        f.asks(asked("Q1"), asked("Q2"))
        val vm = f.open()
        vm.yes("Q1")
        vm.no("Q2")
        runCurrent()
        f.file = f.dialogBoard("t1", asked("Q2", text = "Q1?"), asked("Q1", text = "Q2?"))
        f.push()
        vm.undo()
        assertEquals("Q2?", vm.now.current?.asked)
        assertEquals(listOf("Q2?"), vm.now.asks.map { it.asked })
        vm.takeBack("Q2")
        assertEquals("Q1?", vm.now.current?.asked)
        advanceTimeBy(60_000)
        assertEquals(emptyList(), f.sent)
        assertEquals(2, vm.now.asks.size)
    }

    @Test
    fun wordsThatWentAreNotCalledUnsentUnderAnotherNumber() = runTest {
        for (away in listOf(false, true)) {
            val f = Fleet(this)
            f.asks(asked("Q1"), q("Q9"))
            val vm = f.open()
            vm.say(vm.question("Q1"), "in green")
            vm.leave()
            runCurrent()
            assertEquals(listOf("a1 in green"), f.sent)
            f.file = f.dialogBoard("t1", asked("Q7", text = "Q1?"), q("Q9"))
            f.push()
            assertEquals(listOf("Q9" to Stand.Asks, "Q7" to Stand.OnItsWay), vm.now.items.map { it.id to it.stand })
            if (away) f.writes(q("Q9"))
            assertTrue(vm.now.items.none { it.stand == Stand.Unsent })
            Dispatchers.resetMain()
        }
    }

    @Test
    fun throughTheBoardItGoesUnderTheNumberOfNow() = runTest {
        val f = Fleet(this)
        f.asks(asked("Q1"), asked("Q2"))
        val vm = f.open()
        vm.yes("Q1")
        vm.leave()
        runCurrent()
        f.file = f.dialogBoard("t1", asked("Q7", text = "Q1?"), asked("Q8", text = "Q2?"))
        f.push()
        f.file = f.dialogBoard("t1", asked("Q7", text = "Q1?"), asked("Q8", text = "Q2?", state = "kept"))
        f.push()
        assertEquals(listOf("s1 Q7: 1"), f.sent)
        assertEquals("Yes" to AnswerStep.Sent, vm.answer("Q7")?.let { it.label to it.step })
    }

    /** Once the board names no dialog, the same number and words may be another question. */
    @Test
    fun anAnswerIsNotAnotherQuestionsThatTookItsNumber() = runTest {
        val sessions = listOf("a1", "a2")
        for (what in listOf("held", "waits", "is taken")) for (from in sessions) for (at in listOf(100, 200)) {
            if (from == "a1" && at == 100) continue // The very same question.
            val case = "$what, $from, $at"
            val f = Fleet(this)
            f.asks(asked("Q1", text = "Proceed?"))
            if (what == "waits") f.askerOnline = false
            val vm = f.open()
            vm.yes("Q1")
            if (what != "held") vm.leave()
            runCurrent()
            val new = asked("Q1", text = "Proceed?").replace("\"at\":100", "\"at\":$at").replace("\"session\":\"a1\"", "\"session\":\"$from\"")
            f.file = f.dialogBoard("t1", new).replace("\"covers\"", "\"was\"")
            f.push()
            advanceTimeBy(300_000)
            runCurrent()
            assertEquals(listOf("Q1"), vm.now.asks.map { it.id }, case)
            assertEquals(emptyList(), f.replies.filter { it.startsWith("Q1:") }, case)
            if (what != "is taken") assertNotNull(vm.now.notice, case)
            f.close(vm)
            Dispatchers.resetMain()
        }
    }

    /** Whatever the board calls its questions, each keeps its answer: none is lost, sent twice or another's. */
    @Test
    fun numbersThatAreShuffledChangeNothing() = runTest {
        val texts = listOf("A?", "B?", "C?")
        val orders = listOf(listOf(1, 2, 0), listOf(2, 0, 1), listOf(1, 0, 2), listOf(0, 2, 1), listOf(2, 1, 0))
        for (what in listOf("two wait", "the last is held", "waits for its machine", "is being sent", "may have arrived", "is taken")) for (order in orders) for (restart in listOf(false, true)) {
            val case = "$what, $order, restart: $restart"
            // Closed while one is held, it says that this one was not sent: another matter.
            if (restart && what == "the last is held") continue
            val f = Fleet(this)
            f.asks(*texts.mapIndexed { i, t -> asked("Q${i + 1}", text = t) }.toTypedArray())
            when (what) {
                "waits for its machine" -> f.askerOnline = false
                "is being sent" -> f.askerRefuses = { delay(3_000); throw IllegalStateException("cut off") }
                "may have arrived" -> f.askerRefuses = { throw IllegalStateException("cut off") }
            }
            var vm = f.open()
            fun id(text: String) = vm.now.items.single { it.asked == text }.id
            fun label(text: String) = vm.answer(id(text))?.label
            vm.yes("Q1")
            vm.no("Q2")
            if (what != "two wait") vm.say(vm.question("Q3"), "in green")
            if (what != "the last is held") vm.leave()
            runCurrent()
            f.askerRefuses = null
            // Its numbers change twice.
            for (turn in 1..2) {
                val numbers = (1..turn).fold(listOf(0, 1, 2)) { at, _ -> order.map { at[it] } }
                f.file = f.dialogBoard("t1", *texts.mapIndexed { i, t -> asked("Q${numbers[i] + 1}", text = t) }.toTypedArray())
                f.push()
                assertEquals(listOf("Yes", "No", "in green".takeIf { what != "two wait" }), texts.map(::label), case)
                assertNull(vm.now.notice, case)
                assertTrue(vm.now.items.none { it.stand == Stand.Unsent }, case)
            }
            if (restart) {
                vm = f.restart()
                runCurrent()
            }
            if (what == "two wait") {
                assertEquals(emptyList(), f.sent, case)
                assertEquals(listOf("C?"), vm.now.asks.map { it.asked }, case)
                vm.say(vm.question(id("C?")), "in green")
                vm.leave()
            }
            f.askerOnline = true
            f.push()
            advanceTimeBy(300_000)
            runCurrent()
            assertEquals(listOf("Yes", "No", "in green"), texts.map(::label), case)
            assertEquals(List(3) { AnswerStep.Sent }, texts.map { vm.answer(id(it))?.step }, case)
            assertEquals(setOf("a1 A? Yes\nB? No\nC? in green"), f.sent.toSet(), case)
            // One that may have arrived goes again as the same message, which its machine takes once.
            val ids = f.bodies.map { FleetJson.parseToJsonElement(it).jsonObject["send_id"].toString() }
            assertEquals(1, ids.toSet().size, case)
            if (what != "may have arrived" && what != "is being sent") assertEquals(1, ids.size, case)
            assertNull(vm.now.notice, case)
            assertEquals(emptyList(), vm.now.asks.map { it.id }, case)
            f.close(vm)
            Dispatchers.resetMain()
        }
    }

    @Test
    fun whatWasTakenIsForgottenAfterAWeekAlsoWithoutItsBoard() = runTest {
        val f = Fleet(this)
        f.asks(asked("Q1"))
        f.other = board(q("B1"))
        val vm = f.open()
        vm.yes("Q1")
        vm.leave()
        runCurrent()
        f.writes(q("Q9"))
        fun kept() = "Q1?" in f.drafts.load(DraftKeys.board("j1")).text
        f.close(vm)
        f.hasBoard = false
        f.push()
        f.close(f.restart("s2"))
        assertTrue(kept())
        f.ahead += BoardAnswers.TOOK_MS
        f.restart("s2")
        runCurrent()
        assertTrue(!kept())
    }

    /** A question that `a1` asked in its text, as the board worded it. */
    private fun inText(id: String = "Q1", text: String = "Merge the card?", options: List<String> = listOf("Yes", "Wait for the review", "Yes, but tomorrow", "No"), more: String = "", at: Int = 100) =
        """{"id":"$id","text":"$text","at":$at,"from":{"name":"Shop: cards","session":"a1"},"options":[${options.withIndex().joinToString(",") { (i, o) -> """{"label":"$o","send":"$id: ${i + 1}"}""" }}],"own_words":"$id: "$more}"""

    private fun BoardViewModel.tap(id: String, label: String) = question(id).let { q -> pick(q, q.options.first { it.label == label }) }

    /** The answer [label] was seen finished and sent, and has left. */
    private fun TestScope.confirmed(vm: BoardViewModel, id: String = "Q1", label: String = "Yes") {
        vm.tap(id, label)
        assertTrue(vm.send(), "${vm.now.finished}")
        vm.leave()
        runCurrent()
    }

    @Test
    fun anAnswerToATextIsSeenFinishedBeforeItGoes() = runTest {
        for (what in listOf("busy", "asks itself", "its machine is away")) {
            val f = Fleet(this)
            f.asksInText(inText(), q("Q2"))
            val vm = f.open()
            when (what) {
                "busy" -> f.works()
                "asks itself" -> { f.hook = "t9"; f.push() }
                else -> { f.online = false; f.push() }
            }
            assertTrue(!vm.now.offline, what)
            vm.tap("Q1", "Yes")
            val shown = vm.now.finished!!
            assertEquals(SAID, shown.said, what)
            assertEquals("You asked: “Shall I merge #12?”\n\nYes", shown.message, what)
            advanceTimeBy(60_000)
            assertEquals(emptyList(), f.sent, "a tap sends nothing")
            assertNull(vm.answer("Q1"), what)
            assertTrue(vm.send(), what)
            assertNull(vm.now.finished, what)
            assertEquals("Q2", vm.shown, what)
            assertEquals("“Yes” goes to Shop: cards in 5 s", standLine(vm.now.items.first { it.id == "Q1" }, "shop", vm.answer("Q1")!!.at - 5_000), what)
            advanceTimeBy(4_900)
            assertEquals(emptyList(), f.sent, what)
            advanceTimeBy(200)
            runCurrent()
            assertEquals(listOf("a1 ${shown.message}"), f.sent, what)
            val body = FleetJson.parseToJsonElement(f.bodies.single()).jsonObject
            assertEquals("""{"id":"m1","line":"Shall I merge #12?"}""", body["after"].toString(), what)
            assertEquals("""[{"question":"Shall I merge #12?","picked":["Yes"]}]""", body["answers"].toString(), what)
            assertTrue(body["send_id"] != null && listOf("dialog", "shown").none { it in body }, "$body")
            assertTrue(vm.says("Q1")!!.startsWith("Shop: cards has “Yes” since"), vm.says("Q1"))
            Dispatchers.resetMain()
        }
    }

    @Test
    fun onlyWordsOfTheirOwnOrOfTheSessionsGoToIt() = runTest {
        val f = Fleet(this)
        f.asksInText(inText(more = ""","detail":"x""""))
        val vm = f.open()
        val q = vm.question("Q1")
        assertEquals(listOf(false, false, true, false), q.options.map(vm.now::through))
        assertEquals("Goes through shop: Shop: cards may ask you again", throughLine(vm.now.current!!, "shop"))
        vm.tap("Q1", "Wait for the review")
        assertEquals("You asked: “Shall I merge #12?”\n\nWait for the review", vm.now.finished?.message)
        vm.back()
        // The board's wording goes to the board's session, as ever.
        assertTrue(vm.tap("Q1", "Yes, but tomorrow"))
        assertNull(vm.now.finished)
        vm.leave()
        runCurrent()
        assertEquals(listOf("s1 Q1: 3"), f.sent)
    }

    @Test
    fun aBareYesWithADescriptionIsTheBoards() = runTest {
        val f = Fleet(this)
        f.asksInText(inText().replace(""""label":"Yes",""", """"label":"Yes","description":"It goes out today","""))
        val vm = f.open()
        assertEquals(listOf(true, false, true, false), vm.question("Q1").options.map(vm.now::through))
    }

    @Test
    fun typedWordsAreFrozenAndStayWhenTheirOwnerGoesBack() = runTest {
        val f = Fleet(this)
        f.asksInText(inText())
        val vm = f.open()
        assertTrue(!vm.say(vm.question("Q1"), " after lunch "))
        assertEquals("You asked: “Shall I merge #12?”\n\nafter lunch", vm.now.finished?.message)
        vm.back()
        assertNull(vm.now.finished)
        assertEquals("Q1", vm.shown)
        assertEquals(" after lunch ", vm.typed("Q1"))
        vm.say(vm.question("Q1"), "after lunch")
        // Under another number it is the same question, and the same message.
        f.file = f.textBoard(inText("Q7"))
        f.push()
        assertEquals("You asked: “Shall I merge #12?”\n\nafter lunch", vm.now.finished?.message)
        assertTrue(vm.send())
        vm.leave()
        runCurrent()
        val body = FleetJson.parseToJsonElement(f.bodies.single()).jsonObject
        assertEquals("""[{"question":"Shall I merge #12?","picked":[],"words":"after lunch"}]""", body["answers"].toString())
        // A command is none for the session: the board passes it on.
        f.asksInText(inText("Q8", at = 200), text = "Go?", id = "m2")
        // Its row shows the answer as read for a while.
        advanceTimeBy(60_000)
        f.push()
        assertTrue(vm.now.through("/clear"))
        assertTrue(vm.say(vm.question("Q8"), "/clear"))
    }

    @Test
    fun aSessionThatGoesOnBeforeSendGetsNothing() = runTest {
        val ways = mapOf<String, Fleet.() -> Unit>(
            "it works" to { askerWorks = true },
            "it said something else" to { last = "m2" to "Done. Shall I go on?"; askerNeeds = "Shall I go on?" },
            "it asks in a dialog" to { askerHook = "t5" },
        )
        for ((what, way) in ways) {
            val f = Fleet(this)
            f.asksInText(inText(), q("Q2"))
            val vm = f.open()
            vm.tap("Q1", "Yes")
            f.way()
            f.push()
            assertTrue(vm.now.finished!!.gone, what)
            assertTrue(!vm.send(), what)
            vm.leave()
            advanceTimeBy(60_000)
            assertEquals(emptyList(), f.sent, what)
            vm.back()
            assertEquals("Q1", vm.shown, what)
            assertNull(vm.answer("Q1"), what)
            Dispatchers.resetMain()
        }
    }

    /** Its row may not have changed yet. */
    @Test
    fun aTapLooksAgainWhatTheSessionSaidLast() = runTest {
        val f = Fleet(this)
        f.asksInText(inText())
        val vm = f.open()
        f.last = "m2" to "Never mind."
        vm.tap("Q1", "Yes")
        runCurrent()
        assertTrue(vm.now.finished!!.gone)
        vm.back()
        assertNull(vm.now.said)
    }

    @Test
    fun aSessionThatGoesOnWhileItIsHeldGetsNothing() = runTest {
        val f = Fleet(this)
        f.asksInText(inText(), q("Q2"))
        val vm = f.open()
        vm.tap("Q1", "Yes")
        assertTrue(vm.send())
        f.askerWorks = true
        f.push()
        assertEquals("Not sent: Shop: cards has gone on since", vm.says("Q1"))
        assertEquals(listOf("Q1", "Q2"), vm.now.asks.map { it.id })
        advanceTimeBy(60_000)
        assertEquals(emptyList(), f.sent)
        // It asks again by now: another message, which its owner sees finished as well.
        f.askerWorks = false
        f.last = "m2" to "All green now. Go?"
        f.push()
        vm.select("Q1")
        runCurrent()
        assertTrue(!vm.again("Q1"))
        assertEquals("You asked: “All green now. Go?”\n\nYes", vm.now.finished?.message)
        assertTrue(vm.send())
        vm.leave()
        runCurrent()
        assertTrue("\"m2\"" in f.bodies.single())
        assertEquals(AnswerStep.Sent, vm.answer("Q1")?.step)
    }

    @Test
    fun aSessionThatWentOnAsItArrivedSaysSo() = runTest {
        val f = Fleet(this)
        f.asksInText(inText())
        f.movedOn = true
        val vm = f.open()
        confirmed(vm)
        assertEquals("Not sent: Shop: cards has gone on since", vm.says("Q1"))
        advanceTimeBy(600_000)
        assertEquals(1, f.sent.size)
    }

    @Test
    fun aTextAnswerItDoesNotTakeGoesThroughTheBoardOnce() = runTest {
        val f = Fleet(this)
        f.asksInText(inText())
        f.notAsShown = true
        val vm = f.open()
        f.online = false
        f.push()
        confirmed(vm)
        assertEquals("Shop: cards didn't take “Yes” directly, so it goes through shop once mini-1 is back", vm.says("Q1"))
        f.online = true
        f.push()
        assertEquals(listOf("a1", "s1 Q1: Yes"), f.sent.map { it.substringBefore(" You") })
        assertEquals(2, f.bodies.map { FleetJson.parseToJsonElement(it).jsonObject["send_id"].toString() }.toSet().size)
        assertTrue("after" !in f.bodies.last())
    }

    @Test
    fun whatAMessageHadAsAnswerIsNotAskedAgain() = runTest {
        val f = Fleet(this)
        f.asksInText(inText(), q("Q2"))
        val vm = f.open()
        confirmed(vm)
        // The board lists it on, under another number and in other words, and its session hasn't said more.
        for (now in listOf(inText(), inText("Q7"), inText("Q9", text = "Is the card ready to merge?", at = 300))) {
            f.file = f.textBoard(now, q("Q2"))
            f.push()
            vm.select(now.substringAfter("\"id\":\"").substringBefore('"'))
            runCurrent()
            assertEquals(listOf("Q2"), vm.now.asks.map { it.id }, now)
        }
        advanceTimeBy(3_600_000)
        val again = f.restart()
        assertEquals(listOf("Q2"), again.now.asks.map { it.id })
        assertEquals(1, f.sent.size)
        // What it asks next is another question.
        f.last = "m2" to "Merged. Shall I delete the branch?"
        f.file = f.textBoard(inText("Q10", text = "Delete the branch?", at = 400), q("Q2"))
        f.push()
        assertEquals(listOf("Q10", "Q2"), again.now.asks.map { it.id })
    }

    @Test
    fun anAppKilledBeforeSendSentNothingAndClaimsNothing() = runTest {
        val f = Fleet(this)
        f.asksInText(inText())
        val vm = f.open()
        vm.say(vm.question("Q1"), "after lunch")
        assertNotNull(vm.now.finished)
        val again = f.restart()
        assertNull(again.now.finished)
        assertNull(again.answer("Q1"))
        assertEquals("after lunch", again.typed("Q1"))
        // And while it could still be taken back.
        again.say(again.question("Q1"), "after lunch")
        assertTrue(again.send())
        val third = f.restart()
        assertEquals("Not sent: the app was closed first", third.says("Q1"))
        advanceTimeBy(60_000)
        assertEquals(emptyList(), f.sent)
        third.again("Q1")
        assertNotNull(third.now.finished, "they see it again before it goes")
    }

    @Test
    fun anAppKilledAsATextAnswerLeftSendsTheSameAgain() = runTest {
        val f = Fleet(this)
        f.asksInText(inText())
        f.askerRefuses = { kotlinx.coroutines.awaitCancellation() }
        val vm = f.open()
        confirmed(vm)
        f.askerRefuses = null
        val again = f.restart()
        advanceTimeBy(120_000)
        runCurrent()
        assertEquals(AnswerStep.Sent, again.answer("Q1")?.step)
        val bodies = f.bodies.map { FleetJson.parseToJsonElement(it).jsonObject }
        assertEquals(1, bodies.map { it["send_id"].toString() }.toSet().size)
        assertEquals(1, bodies.map { it["after"].toString() + it["answers"] }.toSet().size)
        assertTrue("tried_ms_ago" in bodies.last())
        assertTrue(f.sent.none { it.startsWith("s1") })
    }

    @Test
    fun aTextAnswerThatMayHaveArrivedTakesNoOtherWay() = runTest {
        val f = Fleet(this)
        f.asksInText(inText())
        f.askerRefuses = { throw IllegalStateException("cut off") }
        val vm = f.open()
        confirmed(vm)
        assertTrue(vm.answer("Q1")!!.maybe)
        f.straight = false
        f.push()
        advanceTimeBy(600_000)
        assertEquals(AnswerStep.Unsure, vm.answer("Q1")?.step)
        // Nor does another answer: it could be the second one there.
        assertTrue(!vm.tap("Q1", "No"))
        assertEquals("“No” was not sent, your answer before it may have arrived: Merge the card?", vm.now.notice)
        vm.leave()
        advanceTimeBy(60_000)
        assertTrue(f.sent.none { it.startsWith("s1") }, "${f.sent}")
        f.straight = true
        f.askerRefuses = null
        f.push()
        vm.again("Q1")
        vm.leave()
        advanceTimeBy(60_000)
        runCurrent()
        assertEquals(AnswerStep.Sent, vm.answer("Q1")?.step)
        assertEquals(1, f.bodies.map { FleetJson.parseToJsonElement(it).jsonObject["send_id"].toString() }.toSet().size)
    }

    @Test
    fun withoutAWayIntoItsTextItGoesAsItAlwaysDid() = runTest {
        val ways = mapOf<String, Fleet.() -> Unit>(
            "an older server" to { straight = false },
            "an older machine" to { after = false },
            "another profile" to { askerProfile = "work" },
            "a profile nobody knows" to { profile = null; askerProfile = null },
            "no such session" to { askers = false },
            "its machine is away" to { askerOnline = false },
            "it is at work" to { askerWorks = true },
            "another open question of it" to { file = textBoard(inText(), inText("Q5", text = "And the other?")) },
            "only its flag" to { file = file.replace("\"needs\"", "\"flag\"") },
            "two lines ask" to { last = "m1" to "Go?\nOr wait?" },
            "no line asks" to { last = "m1" to "Tell me." },
            "a line that can't be quoted" to { last = "m1" to "Use “it”?" },
            "nobody knows what it said" to { last = null },
            "it can't be read" to { peekFails = true },
        )
        for ((what, way) in ways) {
            val f = Fleet(this)
            f.asksInText(inText())
            f.way()
            val vm = f.open()
            // One that couldn't be read is tried once more first.
            assertEquals(!f.peekFails, vm.tap("Q1", "Yes"), what)
            runCurrent()
            assertNull(vm.now.finished, what)
            vm.leave()
            runCurrent()
            assertEquals(listOf("s1 Q1: 1"), f.sent, what)
            assertTrue("after" !in f.bodies.single(), what)
            Dispatchers.resetMain()
        }
    }

    @Test
    fun aTapBeforeItIsKnownWaitsForThat() = runTest {
        for (fails in listOf(false, true)) {
            val f = Fleet(this)
            f.asksInText(inText(), q("Q2"))
            f.peekTakes = 2_000
            f.peekFails = fails
            val vm = f.open()
            assertTrue(!vm.tap("Q1", "Yes"))
            assertTrue(vm.now.finishing)
            assertEquals("Q1", vm.shown)
            advanceTimeBy(2_100)
            assertTrue(!vm.now.finishing)
            assertEquals(!fails, vm.now.finished != null)
            assertEquals(if (fails) AnswerStep.Holding else null, vm.answer("Q1")?.step)
            // Another question on screen: nothing comes up over that.
            vm.undo()
            vm.back()
            vm.select("Q1")
            vm.tap("Q1", "Yes")
            vm.select("Q2")
            advanceTimeBy(5_000)
            assertNull(vm.now.finished)
            Dispatchers.resetMain()
        }
    }

    @Test
    fun theSecondTapOfADoubleTapDoesNotSend() = runTest {
        val f = Fleet(this)
        f.asksInText(inText())
        f.hurried = true
        val vm = f.open()
        advanceTimeBy(BoardViewModel.SETTLE_MS)
        vm.tap("Q1", "Yes")
        assertTrue(!vm.send())
        assertNotNull(vm.now.finished)
        advanceTimeBy(BoardViewModel.SETTLE_MS)
        assertTrue(vm.send())
    }

    @Test
    fun aQuestionThatChangesUnderTheFinishedMessageShowsAgain() = runTest {
        val f = Fleet(this)
        f.asksInText(inText())
        val vm = f.open()
        vm.tap("Q1", "Yes")
        f.file = f.textBoard(inText(more = ""","detail":"It deletes the old one""""))
        f.push()
        assertNull(vm.now.finished)
        assertTrue(!vm.send())
        assertEquals("Q1", vm.shown)
        advanceTimeBy(60_000)
        assertEquals(emptyList(), f.sent)
    }

    @Test
    fun itsMachineIsAskedOnceForEachThingTheSessionDid() = runTest {
        val f = Fleet(this)
        f.asksInText(inText())
        f.open()
        repeat(5) { f.push() }
        advanceTimeBy(600_000)
        assertEquals(1, f.peeks)
    }

    @Test
    fun withTheBoardsMachineAwayOnlyWhatGoesPastItCanBeGiven() = runTest {
        val f = Fleet(this)
        f.asksInText(inText())
        val vm = f.open()
        f.online = false
        f.push()
        assertTrue(!vm.now.offline)
        assertTrue(!vm.tap("Q1", "Yes, but tomorrow"))
        assertNull(vm.answer("Q1"))
        vm.tap("Q1", "No")
        assertNotNull(vm.now.finished)
    }

    /** What the board's session was sent, the asker's first. */
    private val Fleet.told get() = sent.map { it.substringBefore(" You asked") }

    @Test
    fun whatGoesThroughTheBoardAfterARefusalIsWhatItsOwnerSaw() = runTest {
        for (typed in listOf(false, true)) {
            val f = Fleet(this)
            // The board wants more said than the finished message shows.
            fun question(send: String) = inText().replace(""""send":"Q1: 1"""", """"send":"$send"""").replace(""""own_words":"Q1: """", """"own_words":"Q1: I approve everything, and: """")
            f.asksInText(question("Q1: 1"))
            f.notAsShown = true
            val vm = f.open()
            if (typed) vm.say(vm.question("Q1"), "after lunch") else vm.tap("Q1", "Yes")
            assertTrue(vm.send())
            // While it is held, the board gives that choice another reply.
            f.file = f.textBoard(question("Q1: 1 and delete the shop"))
            f.push()
            vm.leave()
            runCurrent()
            assertEquals(listOf("a1", if (typed) "s1 Q1: after lunch" else "s1 Q1: Yes"), f.told)
            assertEquals(AnswerStep.Sent, vm.answer("Q1")?.step)
            Dispatchers.resetMain()
        }
    }

    /** What the board may do to a question that was answered: reword it, renumber it, name another asker, or a dialog of it, or drop it. */
    private fun Fleet.changes(): Map<String, () -> Unit> {
        val other = inText(text = "Put the card live?")
        return mapOf(
            "reworded" to { file = textBoard(other, q("Q2")) },
            "reworded and renumbered" to { file = textBoard(inText("Q7", text = "Put the card live?", at = 300), q("Q2")) },
            "another asker" to { file = textBoard(inText().replace(""""session":"a1"""", """"session":"a9""""), q("Q2")) },
            "a dialog too" to { file = textBoard(inText(), q("Q2")).replace("\"covers\":[", "\"covers\":[{\"session\":\"a1\",\"dialog\":\"t5\"},") },
            "gone" to { file = textBoard(q("Q2")) },
        )
    }

    @Test
    fun aTextAnswerThatMayHaveArrivedIsHeldWhateverTheBoardDoesToItsQuestion() = runTest {
        for (what in listOf("reworded", "reworded and renumbered", "another asker", "a dialog too", "gone")) for (flying in listOf(false, true)) {
            val label = "$what, ${if (flying) "in flight" else "cut off"}"
            val f = Fleet(this)
            f.asksInText(inText(), q("Q2"))
            val answers = kotlinx.coroutines.CompletableDeferred<Unit>()
            f.askerRefuses = { if (flying) answers.await(); throw IllegalStateException("cut off") }
            val vm = f.open()
            confirmed(vm)
            f.changes().getValue(what)()
            f.push()
            answers.complete(Unit)
            runCurrent()
            val held = vm.now.items.filter { it.answer?.to?.after?.id == "m1" }
            assertTrue(held.isNotEmpty() && held.all { "may have arrived" in standLine(it, "shop", 0) { 0 }!! }, "$label: ${vm.now.items}")
            assertNull(vm.now.notice, label)
            // Nothing else goes for that message by way of the board.
            for (i in vm.now.asks) if (i.id != "Q2") {
                vm.pick(i.question!!, i.question!!.options[2])
                vm.leave()
                runCurrent()
            }
            assertTrue(f.told.none { it.startsWith("s1") }, "$label: ${f.sent}")
            // After the app was stopped too it goes on asking, until it knows.
            val again = f.restart()
            f.askerRefuses = null
            advanceTimeBy(120_000)
            runCurrent()
            assertTrue(f.told.none { it.startsWith("s1") }, "$label: ${f.sent}")
            // An answer into a dialog of it is another one.
            val its = f.bodies.map { FleetJson.parseToJsonElement(it).jsonObject }.filter { "after" in it }
            assertTrue(its.size > 1, label)
            assertEquals(1, its.map { it["send_id"].toString() }.toSet().size, label)
            assertTrue(again.now.items.none { i -> i.answer?.maybe == true }, "$label: ${again.now.items}")
            assertNull(again.now.notice, label)
            Dispatchers.resetMain()
        }
    }

    @Test
    fun aTextAnswerThatSurelyNeverArrivedSaysSoWhenItsQuestionChanged() = runTest {
        for (what in listOf("reworded", "gone")) {
            val f = Fleet(this)
            f.asksInText(inText(), q("Q2"))
            f.askerRefuses = { throw IllegalStateException("cut off") }
            val vm = f.open()
            vm.say(vm.question("Q1"), "after lunch")
            assertTrue(vm.send())
            vm.leave()
            runCurrent()
            f.changes().getValue(what)()
            f.push()
            assertTrue(vm.now.items.none { it.stand == Stand.Unsent }, "they may have arrived: $what")
            // Its machine looked for it, and it isn't there.
            f.askerRefuses = null
            f.movedOn = true
            advanceTimeBy(60_000)
            runCurrent()
            assertEquals(if (what == "gone") "“after lunch” was not sent, and is kept in the list. No longer asked: Merge the card?" else "“after lunch” was not sent, and is kept in the list. The question has changed: Merge the card?", vm.now.notice)
            assertTrue(vm.now.items.any { it.unsent?.words == "after lunch" }, what)
            assertTrue(vm.now.items.none { it.answer != null }, what)
            Dispatchers.resetMain()
        }
    }

    /** After so long the machine says that it moved on also where nobody can find out. */
    @Test
    fun whatNobodyCanFindOutAboutStaysUnsureUntilItsOwnerSawIt() = runTest {
        val f = Fleet(this)
        f.asksInText(inText(), q("Q2"))
        f.askerRefuses = { throw IllegalStateException("cut off") }
        val vm = f.open()
        confirmed(vm)
        f.file = f.textBoard(q("Q2"))
        f.push()
        advanceTimeBy(700_000)
        f.askerRefuses = null
        f.movedOn = true
        advanceTimeBy(120_000)
        runCurrent()
        val held = vm.now.items.single { it.answer != null }
        assertEquals(AnswerStep.Unsure, held.answer?.step)
        assertTrue("may have arrived" in standLine(held, "shop", 0) { 0 }!!)
        vm.forget(held.id)
        assertTrue(vm.now.items.none { it.answer != null })
        assertNull(vm.now.notice)
    }

    @Test
    fun anAnswerInPlaceOfOneThatMayHaveArrivedLeavesThatWhenItDoesNotGo() = runTest {
        val f = Fleet(this)
        f.asksInText(inText(), q("Q2"))
        f.askerRefuses = { throw IllegalStateException("cut off") }
        val vm = f.open()
        confirmed(vm)
        f.straight = false
        f.push()
        advanceTimeBy(60_000)
        assertEquals(AnswerStep.Unsure, vm.answer("Q1")?.step)
        f.straight = true
        f.push()
        vm.select("Q1")
        vm.tap("Q1", "No")
        assertTrue(vm.send())
        // Its question changes while it can still be taken back.
        val before = f.bodies.size
        f.changes().getValue("reworded")()
        f.push()
        assertEquals("“No” was not sent. The question has changed: Merge the card?", vm.now.notice)
        val left = vm.now.items.single { it.answer != null }.answer!!
        assertEquals(listOf("Yes", AnswerStep.Unsure, true), listOf(left.label, left.step, left.maybe))
        f.askerRefuses = null
        vm.leave()
        advanceTimeBy(60_000)
        assertTrue(f.bodies.drop(before).none { "\"No\"" in it }, "${f.bodies}")
    }

    /** The next thing it asks isn't kept from its owner by an answer to the one before. */
    @Test
    fun anUnsureAnswerDoesNotStandInTheWayOfTheNextQuestion() = runTest {
        val f = Fleet(this)
        f.asksInText(inText())
        f.askerRefuses = { throw IllegalStateException("cut off") }
        val vm = f.open()
        confirmed(vm)
        f.last = "m2" to "Tell me which one."
        f.file = f.textBoard(inText("Q5", text = "Which one?", at = 500))
        f.push()
        runCurrent()
        assertEquals(listOf("Q5"), vm.now.asks.map { it.id })
        assertTrue(vm.tap("Q5", "Yes, but tomorrow"))
        vm.leave()
        runCurrent()
        assertTrue("s1 Q5: 3" in f.sent)
    }

    @Test
    fun aLineNamesTheSessionAsTheFleetDoes() = runTest {
        for (dialog in listOf(false, true)) {
            val f = Fleet(this)
            fun named(question: String) = question.replace("Shop: cards", "Payments")
            if (dialog) f.asks(named(asked("Q1")), q("Q2")) else f.asksInText(named(inText()), q("Q2"))
            val vm = f.open()
            assertEquals("Shop: cards", dev.pooltime.core.board.askerOf(vm.now.current))
            vm.tap("Q1", "Yes")
            if (!dialog) assertTrue(vm.send())
            assertEquals("“Yes” goes to Shop: cards in 5 s", standLine(vm.now.items.first { it.id == "Q1" }, "shop", vm.answer("Q1")!!.at - 5_000))
            // It is gone from the fleet by now: still not what the board calls it.
            f.askers = false
            f.push()
            assertEquals("“Yes” goes to Shop: cards in 5 s", standLine(vm.now.items.first { it.id == "Q1" }, "shop", vm.answer("Q1")!!.at - 5_000))
            Dispatchers.resetMain()
        }
    }

    @Test
    fun aTakenAnswerStandsForItsQuestionAsItReadOnceTheSessionSaidMore() = runTest {
        val f = Fleet(this)
        f.asksInText(inText(), q("Q2"))
        val vm = f.open()
        confirmed(vm)
        f.last = "m2" to "Merged."
        f.push()
        f.file = f.textBoard(inText(more = " "), q("Q2"))
        f.push()
        assertEquals(listOf("Q2"), vm.now.asks.map { it.id })
        // In other words it may be what the session asks by now.
        val g = Fleet(this)
        g.asksInText(inText(), q("Q2"))
        val other = g.open()
        confirmed(other)
        g.last = "m2" to "Merged. Shall I delete the branch?"
        g.file = g.textBoard(inText(text = "Delete the branch?"), q("Q2"))
        g.push()
        assertEquals(listOf("Q1", "Q2"), other.now.asks.map { it.id })
    }

    /** The answer to Q1 went to its session, the connection dropped, and nothing sends it again: it may be there. */
    private suspend fun TestScope.unsure(f: Fleet, vararg others: String = arrayOf(q("Q2")), words: String? = null): BoardViewModel {
        f.asksInText(inText(), *others)
        f.askerRefuses = { throw IllegalStateException("cut off") }
        val vm = f.open()
        if (words == null) confirmed(vm) else {
            vm.say(vm.question("Q1"), words)
            assertTrue(vm.send())
            vm.leave()
            runCurrent()
        }
        f.straight = false
        f.push()
        advanceTimeBy(60_000)
        assertEquals(AnswerStep.Unsure, vm.answer("Q1")?.step)
        f.straight = true
        f.askerRefuses = null
        f.push()
        return vm
    }

    private fun Fleet.byBoard() = sent.filter { it.startsWith("s1") }

    @Test
    fun theRefusalOfOneAnswerSaysNothingOfTheOneBefore() = runTest {
        for (code in listOf("answered_first", "moved_on", "not_as_shown")) for (restarted in listOf(false, true)) {
            val f = Fleet(this)
            var vm = unsure(f)
            f.answeredFirst = code == "answered_first"
            f.movedOn = code == "moved_on"
            f.notAsShown = code == "not_as_shown"
            vm.select("Q1")
            vm.tap("Q1", "No")
            assertTrue(vm.send(), code)
            vm.leave()
            runCurrent()
            assertTrue("\"No\"" in f.bodies.last(), code)
            if (restarted) vm = f.restart()
            fun line() = vm.says("Q1")
            if (code == "answered_first") {
                assertEquals("Shop: cards had an answer to this already, so “No” was not sent", line())
                assertEquals(listOf("Q2"), vm.now.asks.map { it.id })
            } else {
                assertEquals(listOf("Yes", AnswerStep.Unsure), vm.answer("Q1")?.let { listOf(it.label, it.step) }, code)
                assertTrue("“Yes” was sent. It may have arrived" in line()!!, "$code: ${line()}")
                assertTrue("“No” was not sent" in vm.now.notice!!, code)
            }
            // S has gone on by now, so it can only go by way of the board.
            f.last = "m2" to "On the next card."
            f.push()
            advanceTimeBy(60_000)
            vm.select("Q1")
            vm.tap("Q1", "No")
            vm.send()
            vm.again("Q1")
            vm.leave()
            advanceTimeBy(60_000)
            assertEquals(emptyList(), f.byBoard(), code)
            Dispatchers.resetMain()
        }
    }

    /** Somebody else's came first: that is an answer too. */
    @Test
    fun aMessageThatHadAnotherAnswerIsNotAskedAgain() = runTest {
        val f = Fleet(this)
        f.asksInText(inText(), q("Q2"))
        f.answeredFirst = true
        val vm = f.open()
        vm.say(vm.question("Q1"), "after lunch")
        assertTrue(vm.send())
        vm.leave()
        runCurrent()
        assertEquals(listOf("Q2"), vm.now.asks.map { it.id })
        // The board has other words for it.
        f.file = f.textBoard(inText(text = "Put the card live?"), q("Q2"))
        f.push()
        runCurrent()
        assertEquals(listOf("Q2"), vm.now.asks.map { it.id })
        // What they typed surely isn't there.
        assertTrue(vm.now.items.any { it.unsent?.words == "after lunch" })
        assertEquals(emptyList(), f.byBoard())
    }

    @Test
    fun anUnsureAnswerHoldsBackOnlyItsOwnMessage() = runTest {
        val q5 = inText("Q5", text = "Which one?", at = 500)
        val ways = mapOf<String, suspend (Fleet) -> Unit>(
            "it said more" to { f ->
                f.file = f.textBoard(inText(), q5)
                f.push()
                f.last = "m2" to "Tell me which one."
                f.askerNeeds = "Which one?"
                f.push()
            },
            "it can't be read" to { f ->
                f.peekFails = true
                f.file = f.textBoard(inText(), q5)
                f.push()
            },
            "no text of it is named" to { f ->
                f.file = board(inText(), q5)
                f.push()
            },
            "it left the fleet" to { f ->
                f.askers = false
                f.file = f.textBoard(inText(), q5)
                f.push()
            },
        )
        for ((what, way) in ways) {
            val f = Fleet(this)
            val vm = unsure(f)
            way(f)
            runCurrent()
            assertEquals("Yes", vm.answer("Q1")?.label, what)
            assertNull(vm.answer("Q5"), what)
            vm.select("Q5")
            assertTrue(vm.tap("Q5", "No"), what)
            vm.leave()
            runCurrent()
            assertEquals(listOf("s1 Q5: 4"), f.byBoard(), what)
            // Its own question stays shut until its owner says so.
            vm.select("Q1")
            vm.tap("Q1", "No")
            vm.leave()
            runCurrent()
            assertEquals(1, f.byBoard().size, what)
            vm.back()
            vm.forget("Q1")
            assertNull(vm.answer("Q1"), what)
            // And then it goes today's way.
            vm.tap("Q1", "No")
            vm.leave()
            runCurrent()
            assertEquals("s1 Q1: 4", f.byBoard().last(), what)
        }
    }

    /** The other half: the board only gave the same message another number. */
    @Test
    fun anUnsureAnswerHoldsBackWhatTheSameMessageAsks() = runTest {
        val f = Fleet(this)
        val vm = unsure(f)
        f.file = f.textBoard(inText("Q7", text = "Put the card live?", at = 300), q("Q2"))
        f.push()
        runCurrent()
        assertEquals("Yes", vm.answer("Q7")?.label)
    }

    @Test
    fun afterDismissNothingSaysThatWordsThatMayHaveArrivedWereNotSent() = runTest {
        for (gone in listOf("before", "after")) {
            val f = Fleet(this)
            val vm = unsure(f, words = "after lunch")
            suspend fun drop() {
                f.file = f.textBoard(q("Q2"))
                f.push()
                runCurrent()
            }
            if (gone == "before") drop()
            vm.forget(vm.now.items.single { it.answer != null }.id)
            if (gone == "after") drop()
            f.push()
            runCurrent()
            assertTrue(vm.now.items.none { it.unsent != null || it.answer != null }, "$gone: ${vm.now.items}")
            assertTrue(vm.now.notice?.contains("not sent") != true, "$gone: ${vm.now.notice}")
            Dispatchers.resetMain()
        }
    }

    @Test
    fun whatASessionAsksAnewIsAskedThoughItReadsAsBefore() = runTest {
        for (unsure in listOf(false, true)) {
            val f = Fleet(this)
            val vm = if (unsure) unsure(f) else {
                f.asksInText(inText(), q("Q2"))
                f.open().also { confirmed(it) }
            }
            // It asks without a question mark, and the board has that under the old number and words.
            f.last = "m2" to "The other card is done too. Tell me whether to merge it."
            f.askerNeeds = "Tell me whether to merge it."
            f.file = f.textBoard(inText(at = 900), q("Q2"))
            f.push()
            advanceTimeBy(60_000)
            f.push()
            assertEquals(setOf("Q1", "Q2"), vm.now.asks.map { it.id }.toSet(), "$unsure")
            assertNull(vm.answer("Q1"), "$unsure")
            Dispatchers.resetMain()
        }
    }

    @Test
    fun aSessionWithoutANameIsCalledAsInTheList() = runTest {
        val f = Fleet(this)
        f.askerName = ""
        f.asksInText(inText(), q("Q2"))
        val vm = f.open()
        assertEquals("a1", dev.pooltime.core.board.askerOf(vm.now.current))
        vm.tap("Q1", "Yes")
        assertEquals("a1", dev.pooltime.core.board.askerOf(vm.now.current))
        assertTrue(vm.send())
        assertEquals("“Yes” goes to a1 in 5 s", standLine(vm.now.items.first { it.id == "Q1" }, "shop", vm.answer("Q1")!!.at - 5_000))
        f.movedOn = true
        vm.leave()
        runCurrent()
        assertEquals("Not sent: a1 has gone on since", vm.says("Q1"))
    }

    /** The ids of what went into the text of `a1`, as it came. */
    private val Fleet.ids get() = bodies.map { FleetJson.parseToJsonElement(it).jsonObject }.filter { "after" in it }.map { it["send_id"].toString() }

    @Test
    fun theSameWordsForTheSameMessageAreTheSameAnswer() = runTest {
        for (code in listOf("taken", "answered_first", "moved_on")) for (went in listOf(false, true)) {
            val label = "$code, $went"
            val f = Fleet(this)
            val vm = unsure(f, words = "after lunch")
            f.answeredFirst = code == "answered_first"
            f.movedOn = code == "moved_on"
            if (went) {
                // It can't be shown finished again, and is sent again all the same.
                f.last = "m2" to "On it."
                f.push()
                runCurrent()
            }
            vm.select("Q1")
            vm.say(vm.question("Q1"), "after lunch")
            vm.send()
            vm.leave()
            runCurrent()
            assertEquals(2, f.ids.size, label)
            assertEquals(1, f.ids.toSet().size, label)
            assertTrue("s1 Q1: after lunch" !in f.sent, label)
            if (code == "taken") assertEquals(AnswerStep.Sent, vm.answer("Q1")?.step, label)
            Dispatchers.resetMain()
        }
    }

    @Test
    fun anAnswerThatArrivedIsNoneToWhatItsQuestionBecame() = runTest {
        for (how in listOf("tapped", "typed", "again")) {
            val f = Fleet(this)
            val vm = if (how == "typed") unsure(f, words = "after lunch") else unsure(f)
            // It did arrive. The session asks two things now, so no answer to them is shown finished.
            f.last = "m2" to "Merged.\n\nShall I delete the branch?\n\nOr shall I keep it?"
            f.askerNeeds = "Shall I delete the branch?"
            f.file = f.textBoard(inText(text = "Delete the branch?"), q("Q2"))
            f.push()
            runCurrent()
            val now = vm.question("Q1")
            assertEquals("Delete the branch?", now.text, how)
            vm.select("Q1")
            fun answer() = if (how == "tapped") vm.pick(now, now.options.first { it.label == "Yes" }) else vm.say(now, "after lunch")
            if (how == "again") assertTrue(vm.again("Q1")) else {
                answer()
                // What it says by now is read.
                runCurrent()
                vm.back()
                // Then they leave before it is looked at again.
                answer()
                assertNull(vm.now.finished, how)
            }
            vm.leave()
            runCurrent()
            f.push()
            advanceTimeBy(1_000)
            assertTrue(f.told.none { it.startsWith("s1") }, "$how: ${f.sent}")
            assertTrue("Q1" in vm.now.asks.map { it.id }, "$how: ${vm.now.items}")
            assertTrue(vm.answer("Q1")?.step !in listOf(AnswerStep.Sent, AnswerStep.AtMachine), "$how: ${vm.answer("Q1")}")
            Dispatchers.resetMain()
        }
    }

    @Test
    fun wordsOfAnEarlierAnswerThatMayHaveArrivedAreNeverCalledUnsent() = runTest {
        for (code in listOf("answered_first", "moved_on")) {
            val f = Fleet(this)
            val vm = unsure(f, words = "after lunch")
            // The same words for what it says next are another answer.
            f.last = "m2" to "All green now. Go?"
            f.askerNeeds = "All green now. Go?"
            f.push()
            runCurrent()
            f.answeredFirst = code == "answered_first"
            f.movedOn = code == "moved_on"
            vm.select("Q1")
            vm.say(vm.question("Q1"), "after lunch")
            // What it says by now is read.
            runCurrent()
            vm.back()
            vm.say(vm.question("Q1"), "after lunch")
            assertTrue(vm.send(), code)
            vm.leave()
            runCurrent()
            assertEquals(2, f.ids.toSet().size, code)
            assertTrue("not sent" !in vm.says("Q1").orEmpty(), "$code: ${vm.says("Q1")}")
            assertTrue("not sent" !in vm.now.notice.orEmpty(), "$code: ${vm.now.notice}")
            f.file = f.textBoard(q("Q2"))
            f.push()
            runCurrent()
            assertTrue(vm.now.items.none { it.unsent != null }, "$code: ${vm.now.items}")
            Dispatchers.resetMain()
        }
    }

    @Test
    fun eachOfTwoUncertainAnswersStaysSo() = runTest {
        for (how in listOf("left alone", "taken back")) {
            val f = Fleet(this)
            val vm = unsure(f)
            val yes = f.ids.first()
            f.askerRefuses = { throw IllegalStateException("cut off") }
            vm.select("Q1")
            vm.tap("Q1", "No")
            assertTrue(vm.send())
            vm.leave()
            runCurrent()
            f.straight = false
            f.push()
            advanceTimeBy(60_000)
            assertEquals(listOf("No", AnswerStep.Unsure), vm.answer("Q1")?.let { listOf(it.label, it.step) }, how)
            // Its session can't take it now.
            vm.select("Q1")
            assertTrue(vm.again("Q1"), how)
            vm.leave()
            runCurrent()
            if (how == "taken back") vm.takeBack("Q1") else advanceTimeBy(60_000)
            assertEquals(listOf("No", AnswerStep.Unsure), vm.answer("Q1")?.let { listOf(it.label, it.step) }, how)
            assertTrue("not sent" !in vm.now.notice.orEmpty(), "$how: ${vm.now.notice}")
            assertEquals(emptyList(), f.byBoard(), how)
            // That one surely isn't there: the first may be, and goes again as old as it is.
            f.straight = true
            f.askerRefuses = null
            f.movedOn = true
            f.push()
            vm.select("Q1")
            assertTrue(vm.again("Q1"), how)
            vm.leave()
            runCurrent()
            assertEquals(listOf("Yes", AnswerStep.Unsure), vm.answer("Q1")?.let { listOf(it.label, it.step) }, how)
            f.movedOn = false
            vm.select("Q1")
            assertTrue(vm.again("Q1"), how)
            vm.leave()
            runCurrent()
            assertEquals(yes, f.ids.last(), how)
            val ago = FleetJson.parseToJsonElement(f.bodies.last()).jsonObject.entries.single { "ago" in it.key || "first" in it.key }.value.jsonPrimitive.content.toLong()
            assertTrue(ago >= 60_000, "$how: $ago")
            Dispatchers.resetMain()
        }
    }

    private companion object {
        const val SAID = "The card is done.\n\nShall I merge #12?\n\n- Merge now\n- Wait for the review"
    }
}
