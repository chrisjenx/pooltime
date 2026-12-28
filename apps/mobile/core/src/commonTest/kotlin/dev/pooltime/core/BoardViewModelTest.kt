package dev.pooltime.core

import dev.pooltime.core.board.AnswerSender
import dev.pooltime.core.board.AnswerStep
import dev.pooltime.core.board.BoardAnswers
import dev.pooltime.core.board.BoardCache
import dev.pooltime.core.board.BoardInfo
import dev.pooltime.core.board.BoardPictures
import dev.pooltime.core.board.BoardReader
import dev.pooltime.core.board.Boards
import dev.pooltime.core.board.PictureState
import dev.pooltime.core.board.standLine
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.outbox.OutState
import dev.pooltime.core.outbox.Outbox
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.ConnectionRepository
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
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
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

        /** The id `s1` has now, and where it runs. */
        var id = "s1"
        var machine = "mini-1"
        var pictures = HttpStatusCode.OK

        /** The stream says something at once. */
        var connects = true
        val replies = mutableListOf<String>()
        var refuse: (suspend () -> Nothing)? = null
        var replyStatus = HttpStatusCode.OK
        var replyBody = """{"machine":"mini-1","result":{"ok":true}}"""
        private var stream: ByteChannel? = null
        private val json = headersOf(HttpHeaders.ContentType, "application/json")
        private val engine = testEngine(scope.testScheduler) { req ->
            val path = req.url.encodedPath
            when {
                path.endsWith("/events") -> respond(ByteChannel().also { stream = it; if (connects) it.event(snapshot()) }, HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "text/event-stream"))
                "/files/" in path -> {
                    val name = req.url.parameters["path"].orEmpty()
                    val status = if (name.endsWith(".json")) fileStatus else pictures
                    fetched++
                    log += "file ${req.url.parameters["session"]}" + if (name.endsWith(".json")) "" else " ${path.substringAfterLast('/')}"
                    respond(if (status != HttpStatusCode.OK) """{"error":"no such file"}""" else if ("/j2/" in name) other!! else file, status, json)
                }
                req.method == HttpMethod.Post -> {
                    val text = FleetJson.parseToJsonElement(req.body.toByteArray().decodeToString()).jsonObject.getValue("text").jsonPrimitive.content
                    replies += text
                    log += "${path.substringAfter("/sessions/").substringBefore('/')} $text"
                    refuse?.invoke()
                    respond(replyBody, replyStatus, json)
                }
                else -> error(path)
            }
        }
        private val conn = ConnectionRepository(CredentialStore(MemoryStore()).apply { save(creds) }) { s, _, t -> FleetApi(engine, s, t) }
        val files = MemoryFileCache()
        val driver = Disk(testDriver())
        val clock = { scope.testScheduler.currentTime }
        val repo = SessionsRepository(conn, scope.backgroundScope, cache = files, clock = clock)
        var drafts = DraftStore(driver, scope.backgroundScope)
        var online = true
        var once = false
        var hook: String? = null
        var outbox = outbox()
        private fun outbox() = Outbox(driver, repo.state, scope.backgroundScope, clock) { m, images, ago ->
            repo.reply(m.session, m.text, images, m.id, ago, m.dialog, m.answers.ifEmpty { null })
        }

        init {
            Dispatchers.setMain(StandardTestDispatcher(scope.testScheduler))
        }

        private var boards = boards()
        private fun boards(): Boards {
            val reader = BoardReader(repo.state, conn, BoardCache(files), scope.backgroundScope, StandardTestDispatcher(scope.testScheduler), clock)
            return Boards(BoardAnswers(AnswerSender(outbox, repo.state, clock), reader, drafts, scope.backgroundScope, clock), reader, BoardPictures(conn, scope.backgroundScope))
        }

        private fun row() = FleetSession(
            machine = machine, sessionId = id, jobId = "j1", name = "shop assistant", state = SessionState.Working,
            board = BoardInfo("shop", 3, "${file.hashCode()}", "/home/user/j1/board.json"), dialogHook = hook,
        )

        private fun rows() = listOf(row()) + listOfNotNull(
            other?.let { row().copy(sessionId = "s2", jobId = "j2", name = "bakery assistant", board = BoardInfo("bakery", 1, "${it.hashCode()}", "/home/user/j2/board.json")) },
        )

        private fun snapshot() = Snapshot(
            machines = listOf(MachineInfo(name = machine, online = online, capabilities = if (once) listOf(Capability.REPLY_ONCE) else emptyList())),
            serverCapabilities = if (once) listOf(Capability.REPLY_ONCE) else emptyList(),
            sessions = if (online) rows() else emptyList(),
            offlineSessions = if (online) emptyList() else rows().map { it.copy(offlineSince = 1) },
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

        /** The session writes its board. */
        suspend fun writes(vararg questions: String) {
            file = board(*questions)
            push()
        }

        fun open(start: Boolean = true, session: String = "s1"): BoardViewModel {
            if (start) repo.start()
            return BoardViewModel(session, repo, boards, clock).also { scope.runCurrent() }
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
            drafts = DraftStore(driver, scope.backgroundScope)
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
}
