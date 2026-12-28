package dev.pooltime.core

import dev.pooltime.core.board.AnswerSender
import dev.pooltime.core.board.AnswerStep
import dev.pooltime.core.board.BoardAnswers
import dev.pooltime.core.board.BoardCache
import dev.pooltime.core.board.BoardInfo
import dev.pooltime.core.board.BoardPictures
import dev.pooltime.core.board.Boards
import dev.pooltime.core.board.PictureState
import dev.pooltime.core.board.standLine
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.net.FleetApi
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

    /** A server with one session that has a board; [file] is what the file route has. */
    private inner class Fleet(val scope: TestScope) {
        var file = board(q("Q1"), q("Q2"), q("Q3"))
        var fileStatus = HttpStatusCode.OK
        var version = 1
        var fetched = 0
        val replies = mutableListOf<String>()
        var refuse: (suspend () -> Nothing)? = null
        var replyStatus = HttpStatusCode.OK
        var replyBody = """{"machine":"mini-1","result":{"ok":true}}"""
        private var stream: ByteChannel? = null
        private val json = headersOf(HttpHeaders.ContentType, "application/json")
        private val engine = testEngine(scope.testScheduler) { req ->
            val path = req.url.encodedPath
            when {
                path.endsWith("/events") -> respond(ByteChannel().also { stream = it; it.event(snapshot()) }, HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "text/event-stream"))
                "/files/" in path -> {
                    fetched++
                    respond(if (fileStatus == HttpStatusCode.OK) file else """{"error":"no such file"}""", fileStatus, json)
                }
                req.method == HttpMethod.Post -> {
                    replies += FleetJson.parseToJsonElement(req.body.toByteArray().decodeToString()).jsonObject.getValue("text").jsonPrimitive.content
                    refuse?.invoke()
                    respond(replyBody, replyStatus, json)
                }
                else -> error(path)
            }
        }
        private val conn = ConnectionRepository(CredentialStore(MemoryStore()).apply { save(creds) }) { s, _, t -> FleetApi(engine, s, t) }
        val files = MemoryFileCache()
        val driver = testDriver()
        val clock = { scope.testScheduler.currentTime }
        val repo = SessionsRepository(conn, scope.backgroundScope, cache = files, clock = clock)
        var drafts = DraftStore(driver, scope.backgroundScope)
        var online = true
        var once = false
        var hook: String? = null
        var outbox = outbox()
        private fun outbox() = Outbox(driver, repo, scope.backgroundScope, clock)

        init {
            Dispatchers.setMain(StandardTestDispatcher(scope.testScheduler))
        }

        private var boards = boards()
        private fun boards() = Boards(BoardAnswers(AnswerSender(outbox, repo.state, clock), drafts, scope.backgroundScope, clock), BoardCache(files), BoardPictures(conn, scope.backgroundScope))

        private fun row() = FleetSession(
            machine = "mini-1", sessionId = "s1", jobId = "s1", name = "shop assistant", state = SessionState.Working,
            board = BoardInfo("shop", 3, "$version", "/home/user/board.json"), dialogHook = hook,
        )

        private fun snapshot() = Snapshot(
            machines = listOf(MachineInfo(name = "mini-1", online = online, capabilities = if (once) listOf(Capability.REPLY_ONCE) else emptyList())),
            serverCapabilities = if (once) listOf(Capability.REPLY_ONCE) else emptyList(),
            sessions = if (online) listOf(row()) else emptyList(),
            offlineSessions = if (online) emptyList() else listOf(row().copy(offlineSince = 1)),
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
            version++
            push()
        }

        fun open(start: Boolean = true): BoardViewModel {
            if (start) repo.start()
            return BoardViewModel("s1", repo, conn, boards, StandardTestDispatcher(scope.testScheduler), clock).also { scope.runCurrent() }
        }

        /** The app is killed and started again: what is on the device stays. */
        fun restart(): BoardViewModel {
            drafts.flush()
            drafts = DraftStore(driver, scope.backgroundScope)
            outbox = outbox()
            boards = boards()
            return open(start = false)
        }
    }

    private val BoardViewModel.now get() = ui.value
    private val BoardViewModel.shown get() = ui.value.current?.id
    private fun BoardViewModel.question(id: String) = ui.value.items.first { it.id == id }.question!!
    private fun BoardViewModel.answer(id: String) = ui.value.items.firstOrNull { it.id == id }?.answer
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
        vm.type("Q1", "make it blue")
        vm.say(vm.question("Q1"), "make it blue")
        assertEquals("Q2", vm.shown)
        advanceTimeBy(3_000)
        vm.undo()
        runCurrent()
        assertEquals("Q1", vm.shown)
        assertNull(vm.answer("Q1"))
        assertEquals("make it blue", vm.words("Q1"))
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
        assertEquals("make it blue", vm.words("Q1"), "sent, not known to have arrived")
        // Even over a restart of the app.
        val again = f.restart()
        assertEquals("make it blue", again.words("Q1"))
        assertEquals(AnswerStep.Sent, again.answer("Q1")?.step)
        f.writes(q("Q2"), q("Q3"))
        assertEquals("", again.words("Q1"))
        assertTrue(again.now.items.none { it.stand == Stand.Unsent })
        assertEquals("", f.drafts.load(DraftKeys.boardAnswers("s1")).text)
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
        assertEquals("make it blue", vm.words("Q1"))
        f.replyStatus = HttpStatusCode.OK
        f.replyBody = """{"machine":"mini-1","result":{"ok":true}}"""
        vm.again("Q1")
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
        vm.type("Q1", "make it green")
        vm.again("Q1")
        vm.leave()
        runCurrent()
        assertEquals(listOf("Q1: make it blue", "Q1: make it green"), f.replies)
        assertEquals(AnswerStep.Sent, vm.answer("Q1")?.step)
        assertEquals("make it green", vm.words("Q1"))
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
        f.replyStatus = HttpStatusCode.OK
        f.replyBody = """{"machine":"mini-1","result":{"ok":true}}"""
        // The app being closed in between changes nothing.
        val again = f.restart()
        advanceTimeBy(2_000)
        runCurrent()
        assertEquals(AnswerStep.Sent, again.answer("Q1")?.step)
    }

    @Test
    fun anAnswerThatHasNotGoneIsNotSentOnceNobodyAsks() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        f.online = false
        vm.say(vm.question("Q1"), "make it blue")
        f.push()
        advanceTimeBy(5_100)
        runCurrent()
        assertEquals(AnswerStep.Waiting, vm.answer("Q1")?.step)
        f.online = true
        f.hook = "t9" // Still not: it would answer the session's own question.
        f.push()
        advanceTimeBy(60_000)
        assertEquals("once its own question is answered", vm.answer("Q1")?.why)
        f.writes(q("Q2"), q("Q3"))
        f.hook = null
        f.push()
        advanceTimeBy(60_000)
        assertEquals(emptyList(), f.replies)
        assertEquals("make it blue", vm.now.items.firstNotNullOf { it.unsent }.words)
        assertEquals(emptyList(), f.outbox.messages.value)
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
        // Not taken for long: sent again, and the row of the first try is not it.
        vm.again("Q1")
        runCurrent()
        assertEquals(setOf("row1"), f.outbox.messages.value.last().known)
        assertEquals(listOf("Q1: 1", "Q2: 1", "Q2: 1", "Q1: 1"), f.replies)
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
        assertEquals("No longer asked: Q2?", vm.now.notice)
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
        vm.type("Q1", "make it blue")
        vm.type("Q2", "not yet")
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
        vm.type("Q1", "later")
        vm.yes("Q1")
        vm.say(vm.question("Q1"), "later")
        advanceTimeBy(60_000)
        assertEquals(emptyList(), f.replies)
        assertNull(vm.answer("Q1"))
        assertEquals("later", vm.words("Q1"))
        f.online = true
        f.push()
        assertTrue(!vm.now.offline)
        assertEquals("later", vm.words("Q1"))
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
    fun aDialogOfTheSessionsOwnDoesNotGetTheAnswer() = runTest {
        val f = Fleet(this)
        val vm = f.open()
        vm.yes("Q1")
        vm.dialogOpen(true)
        advanceTimeBy(5_100)
        runCurrent()
        assertEquals(emptyList(), f.replies)
        assertEquals(AnswerStep.Failed, vm.answer("Q1")?.step)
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
}
