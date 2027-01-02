package dev.pooltime.core

import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.FleetApiFactory
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.sessions.Group
import dev.pooltime.core.sessions.stateGroup
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryStore
import io.ktor.client.engine.mock.MockEngine
import io.ktor.client.engine.mock.MockEngineConfig
import io.ktor.client.engine.mock.MockRequestHandleScope
import io.ktor.client.request.HttpRequestData
import io.ktor.client.request.HttpResponseData
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestCoroutineScheduler
import io.ktor.client.engine.mock.respond
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import io.ktor.utils.io.ByteReadChannel
import io.ktor.utils.io.writeStringUtf8
import kotlin.io.encoding.Base64
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.coroutines.launch
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.store.MemoryFileCache
import dev.pooltime.core.net.ApiError

/** A mock engine on the test scheduler, so virtual time drives it. */
fun testEngine(
    scheduler: TestCoroutineScheduler,
    handler: suspend MockRequestHandleScope.(HttpRequestData) -> HttpResponseData,
) = MockEngine(MockEngineConfig().apply {
    dispatcher = StandardTestDispatcher(scheduler)
    addHandler(handler)
})

class SessionsRepositoryTest {
    private val creds = Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")

    @Test
    fun followsTheStreamAndReconnectsWithBackoff() = runTest {
        var calls = 0
        val engine = testEngine(testScheduler) {
            calls++
            when (calls) {
                1 -> respond(
                    ByteReadChannel("event: snapshot\ndata: {\"sessions\":[{\"session_id\":\"a\"}]}\n\n"),
                    HttpStatusCode.OK,
                    headersOf(HttpHeaders.ContentType, "text/event-stream"),
                )
                2 -> respond("""{"error":"boom"}""", HttpStatusCode.InternalServerError)
                else -> respond("""{"error":"revoked"}""", HttpStatusCode.Unauthorized)
            }
        }
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(store) { s, _, t -> FleetApi(engine, s, t) }
        val repo = SessionsRepository(conn, backgroundScope)
        repo.start()
        runCurrent()
        // The first stream delivered a snapshot and ended: asked again at once, and nothing said.
        assertEquals("a", repo.state.value.snapshot!!.sessions.single().sessionId)
        assertIs<Link.Live>(repo.state.value.link)
        advanceTimeBy(201)
        runCurrent()
        assertEquals(2, calls)
        assertIs<Link.Reconnecting>(repo.state.value.link)
        // That one failed: 1 s, then a 401 stops retrying, the last snapshot stays.
        advanceTimeBy(500)
        runCurrent()
        assertEquals(2, calls)
        advanceTimeBy(600)
        runCurrent()
        assertEquals(3, calls)
        val link = repo.state.value.link
        assertIs<Link.Failed>(link)
        assertIs<ApiError.Unauthorized>(link.error)
        assertEquals("a", repo.state.value.snapshot!!.sessions.single().sessionId)
    }

    @Test
    fun aGuessedWaitIsTakenByWhatTheSessionDoes() = runTest {
        val row = """{"session_id":"lead","state":"blocked","status":"idle","needs":"Tell me when it may go out","guessed":true,"board":{"waiting":0,"version":"1","path":"/b","live":true}}"""
        val engine = testEngine(testScheduler) {
            respond(ByteReadChannel("event: snapshot\ndata: {\"sessions\":[$row]}\n\n"), HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "text/event-stream"))
        }
        val conn = ConnectionRepository(CredentialStore(MemoryStore()).apply { save(creds) }) { s, _, t -> FleetApi(engine, s, t) }
        val cache = MemoryFileCache()
        val repo = SessionsRepository(conn, backgroundScope, cache = cache)
        repo.start()
        runCurrent()
        assertEquals(Group.Idle, stateGroup(repo.state.value.snapshot!!.sessions.single()))
        // From the device's copy too, at the next launch.
        assertEquals(Group.Idle, stateGroup(SessionsRepository(conn, backgroundScope, cache = cache).state.value.snapshot!!.sessions.single()))
    }

    @Test
    fun aGuessedWaitIsNoneAfterAPullToRefreshNorOffline() = runTest {
        val row = """{"session_id":"lead","state":"blocked","status":"idle","needs":"Tell me when it may go out","guessed":true,"board":{"waiting":0,"version":"1","path":"/b","live":true}}"""
        val engine = testEngine(testScheduler) { req ->
            val body = if (req.url.encodedPath.endsWith("/sessions")) """{"sessions":[$row],"offline_sessions":[${row.replace("lead", "away")}]}""" else """{"machine":"m","result":{"ok":true}}"""
            respond(body, HttpStatusCode.OK)
        }
        val conn = ConnectionRepository(CredentialStore(MemoryStore()).apply { save(creds) }) { s, _, t -> FleetApi(engine, s, t) }
        val repo = SessionsRepository(conn, backgroundScope, settleMs = 0, clock = { testScheduler.currentTime })
        repo.refresh()
        repo.stop()
        fun groups() = repo.state.value.snapshot!!.let { it.sessions + it.offlineSessions }.map(::stateGroup)
        assertEquals(listOf(Group.Idle, Group.Idle), groups())
        // Also where an action is shown on top of it.
        repo.pin("lead", true)
        assertEquals(listOf(Group.Idle, Group.Idle), groups())
        assertTrue(repo.state.value.snapshot!!.sessions.single().pinned)
    }

    @Test
    fun aReplyToASessionWhoseQuestionAnotherHasMovesItToWorkAtOnce() = runTest {
        val row = """{"session_id":"a","state":"blocked","needs":"Which layout?","with":{"name":"shop lead","session":"lead"}}"""
        val gate = kotlinx.coroutines.CompletableDeferred<Unit>()
        val engine = testEngine(testScheduler) { req ->
            if (req.url.encodedPath.endsWith("/sessions")) return@testEngine respond("""{"sessions":[$row]}""", HttpStatusCode.OK)
            gate.await()
            respond("""{"error":"it moved on"}""", HttpStatusCode.Conflict)
        }
        val conn = ConnectionRepository(CredentialStore(MemoryStore()).apply { save(creds) }) { s, _, t -> FleetApi(engine, s, t) }
        val repo = SessionsRepository(conn, backgroundScope, clock = { testScheduler.currentTime })
        repo.refresh()
        repo.stop()
        val job = backgroundScope.launch { runCatching { repo.reply("a", "The first") } }
        runCurrent()
        fun shown() = repo.state.value.snapshot!!.sessions.single()
        val replied = shown()
        gate.complete(Unit)
        job.join()
        assertEquals(Group.Working, stateGroup(replied))
        assertNull(replied.with)
        // Not the agent's word yet: no answer is known to have been read.
        assertTrue(replied.unsettled)
        assertEquals("shop lead", shown().with?.name)
        assertTrue(!shown().unsettled)
    }

    @Test
    fun aQuestionThatComesRightAfterAReplyShowsAtOnce() = runTest {
        var row = """{"session_id":"a","state":"done"}"""
        val repo = replied { row }
        repo.reply("a", "Go on")
        row = """{"session_id":"a","state":"blocked","dialog":"d1","needs":"answer: Which one?"}"""
        repo.refresh()
        repo.stop()
        assertEquals("d1", repo.state.value.snapshot!!.sessions.single().dialog)
        assertEquals(Group.NeedsInput, stateGroup(repo.state.value.snapshot!!.sessions.single()))
    }

    @Test
    fun theQuestionThatAReplyAnsweredStaysHiddenAndTheNextOneDoesNot() = runTest {
        var row = """{"session_id":"a","state":"blocked","dialog":"d1","needs":"answer: Which one?"}"""
        val repo = replied { row }
        repo.reply("a", "The first")
        // The agent has not reported since.
        repo.refresh()
        repo.stop()
        fun shown() = repo.state.value.snapshot!!.sessions.single()
        assertEquals(Group.Working, stateGroup(shown()))
        row = """{"session_id":"a","state":"blocked","dialog":"d2","needs":"answer: And then?"}"""
        repo.refresh()
        repo.stop()
        assertEquals(Group.NeedsInput, stateGroup(shown()))
        assertEquals("answer: And then?", shown().needs)
    }

    @Test
    fun anAnsweredQuestionStaysHiddenWhenItsDialogGetsItsId() = runTest {
        var row = """{"session_id":"a","state":"blocked","dialog":"unwritten:1","needs":"answer: Which one?"}"""
        val repo = replied { row }
        repo.reply("a", "The first")
        row = """{"session_id":"a","state":"blocked","dialog":"toolu_1","needs":"answer: Which one?"}"""
        repo.refresh()
        repo.stop()
        assertEquals(Group.Working, stateGroup(repo.state.value.snapshot!!.sessions.single()))
    }

    /** An id only ever goes from a stand-in to the real one, so this is another question, whatever it says. */
    @Test
    fun aStandInAfterAnAnsweredQuestionThatHadItsIdIsANewOne() = runTest {
        var row = """{"session_id":"a","state":"blocked","dialog":"toolu_1","needs":"answer: Which one?"}"""
        val repo = replied { row }
        repo.reply("a", "The first")
        row = """{"session_id":"a","state":"blocked","dialog":"unwritten:2","needs":"answer: Which one?"}"""
        repo.refresh()
        repo.stop()
        assertEquals(Group.NeedsInput, stateGroup(repo.state.value.snapshot!!.sessions.single()))
    }

    /** A dialog that isn't in the conversation has no id for a while: the list has only what it asks. */
    @Test
    fun aQuestionWithNoIdYetAfterAnAnsweredOneIsANewOne() = runTest {
        var row = """{"session_id":"a","state":"blocked","dialog":"toolu_1","needs":"answer: Which one?"}"""
        val repo = replied { row }
        repo.reply("a", "The first")
        // The answered one, which the agent no longer finds open.
        row = """{"session_id":"a","state":"blocked","needs":"answer: Which one?"}"""
        repo.refresh()
        repo.stop()
        fun shown() = repo.state.value.snapshot!!.sessions.single()
        assertEquals(Group.Working, stateGroup(shown()))
        row = """{"session_id":"a","state":"blocked","needs":"answer: Which one?","asked":{"text":"Which one?"}}"""
        repo.refresh()
        repo.stop()
        assertEquals(Group.NeedsInput, stateGroup(shown()))
    }

    @Test
    fun whatTheServerListedShowsOnceAReplyHasHadItsTime() = runTest {
        val (repo, list) = following()
        repo.reply("a", "Go on")
        list("""{"session_id":"a","state":"done","name":"x"}""")
        fun shown() = repo.state.value.snapshot!!.sessions.single()
        assertEquals(Group.Working, stateGroup(shown()))
        // No list comes any more.
        advanceTimeBy(1_100)
        runCurrent()
        assertEquals(SessionState.Done, shown().state)
        repo.stop()
    }

    @Test
    fun aReplyStaysShownWhereNoListCanCome() = runTest {
        val (repo, list) = following()
        repo.reply("a", "Go on")
        list("""{"session_id":"a","state":"done","name":"x"}""")
        // The app goes to the background before the list that shows the reply.
        repo.stop()
        advanceTimeBy(60_000)
        runCurrent()
        assertEquals(Group.Working, stateGroup(repo.state.value.snapshot!!.sessions.single()))
    }

    /** A repository that follows a stream with one finished session, and how to send its next list. */
    private suspend fun kotlinx.coroutines.test.TestScope.following(): Pair<SessionsRepository, suspend (String) -> Unit> {
        val stream = io.ktor.utils.io.ByteChannel(autoFlush = true)
        val engine = testEngine(testScheduler) { req ->
            if (req.url.encodedPath.endsWith("/events")) respond(stream, HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "text/event-stream"))
            else respond("""{"machine":"m","result":{"ok":true}}""", HttpStatusCode.OK)
        }
        val conn = ConnectionRepository(CredentialStore(MemoryStore()).apply { save(creds) }) { s, _, t -> FleetApi(engine, s, t) }
        val repo = SessionsRepository(conn, backgroundScope, settleMs = 1_000, clock = { testScheduler.currentTime })
        val list: suspend (String) -> Unit = { row ->
            stream.writeStringUtf8("event: snapshot\ndata: {\"sessions\":[$row]}\n\n")
            runCurrent()
        }
        repo.start()
        list("""{"session_id":"a","state":"done"}""")
        return repo to list
    }

    @Test
    fun aReplyWithNoListSinceStaysShown() = runTest {
        val repo = replied { """{"session_id":"a","state":"done"}""" }
        repo.reply("a", "Go on")
        advanceTimeBy(60_000)
        runCurrent()
        assertEquals(Group.Working, stateGroup(repo.state.value.snapshot!!.sessions.single()))
    }

    /** A repository that has read [row] once, against a server that takes every command. */
    private suspend fun kotlinx.coroutines.test.TestScope.replied(row: () -> String): SessionsRepository {
        val engine = testEngine(testScheduler) { req ->
            val body = if (req.url.encodedPath.endsWith("/sessions")) """{"sessions":[${row()}]}""" else """{"machine":"m","result":{"ok":true}}"""
            respond(body, HttpStatusCode.OK)
        }
        val conn = ConnectionRepository(CredentialStore(MemoryStore()).apply { save(creds) }) { s, _, t -> FleetApi(engine, s, t) }
        val repo = SessionsRepository(conn, backgroundScope, settleMs = 1_000, clock = { testScheduler.currentTime })
        repo.refresh()
        repo.stop()
        return repo
    }

    @Test
    fun joinStoresCredentialsAndRefusesMachineCodes() = runTest {
        var role = "admin"
        val engine = testEngine(testScheduler) { respond("""{"token":"ptf_new","role":"$role","name":"phone"}""", HttpStatusCode.OK) }
        val store = CredentialStore(MemoryStore())
        val factory = FleetApiFactory { s, _, t -> FleetApi(engine, s, t) }
        val conn = ConnectionRepository(store, factory)
        val code = "ptj1." + Base64.UrlSafe.withPadding(Base64.PaddingOption.ABSENT).encode(
            """{"url":"https://fleet.example.lan:3470","fingerprint":"${"cd".repeat(32)}","code":"x"}""".encodeToByteArray(),
        )
        val c = conn.join(code)
        assertEquals("ptf_new", c.token)
        assertEquals("cd".repeat(32), c.fingerprint)
        assertEquals(c, store.load())
        assertEquals(c, conn.credentials.value)
        conn.leave()
        assertNull(store.load())
        role = "machine"
        assertFailsWith<ApiError.Forbidden> { conn.join(code) }
        assertNull(store.load())
    }

    @Test
    fun actionsShowAtOnceAndRevertWhenRefused() = runTest {
        var stopOk = true
        val gate = kotlinx.coroutines.CompletableDeferred<Unit>()
        val engine = testEngine(testScheduler) { req ->
            val path = req.url.encodedPath
            when {
                path.endsWith("/sessions") -> respond("""{"sessions":[{"session_id":"a","name":"x","state":"blocked"}]}""", HttpStatusCode.OK)
                path.endsWith("/stop") -> {
                    gate.await()
                    if (stopOk) respond("""{"machine":"m","result":{"ok":true}}""", HttpStatusCode.OK)
                    else respond("""{"machine":"m","result":{"ok":false,"error":"nope"}}""", HttpStatusCode.OK)
                }
                else -> respond("""{"machine":"m","result":{"ok":true}}""", HttpStatusCode.OK)
            }
        }
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(store) { srv, _, t -> FleetApi(engine, srv, t) }
        val repo = SessionsRepository(conn, backgroundScope, settleMs = 1_000, clock = { testScheduler.currentTime })
        repo.refresh()
        repo.stop()
        val job = backgroundScope.launch { repo.stopSession("a") }
        runCurrent()
        // Shown stopped while the command is still in flight.
        assertEquals(SessionState.Stopped, repo.state.value.snapshot!!.sessions.single().state)
        gate.complete(Unit)
        job.join()
        // The server's snapshot (still blocked: the agent hasn't reported yet) does not undo it...
        repo.refresh()
        repo.stop()
        assertEquals(SessionState.Stopped, repo.state.value.snapshot!!.sessions.single().state)
        // ...until the settle time has passed.
        kotlinx.coroutines.delay(1_500)
        stopOk = false
        val failed = runCatching { repo.stopSession("a") }
        assertTrue(failed.isFailure)
        assertEquals(SessionState.Blocked, repo.state.value.snapshot!!.sessions.single().state)
        // Remove hides the row at once.
        backgroundScope.launch { repo.removeSession("a") }
        runCurrent()
        assertTrue(repo.state.value.snapshot!!.sessions.isEmpty())
    }

    @Test
    fun theLastSnapshotIsCachedForTheNextLaunch() = runTest {
        val engine = testEngine(testScheduler) {
            respond(ByteReadChannel("event: snapshot\ndata: {\"sessions\":[{\"session_id\":\"c\"}]}\n\n"), HttpStatusCode.OK)
        }
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(store) { srv, _, t -> FleetApi(engine, srv, t) }
        val cache = MemoryFileCache()
        val first = SessionsRepository(conn, backgroundScope, cache = cache)
        first.start()
        runCurrent()
        first.stop()
        val next = SessionsRepository(conn, backgroundScope, cache = cache)
        assertTrue(next.state.value.cached)
        assertEquals("c", next.state.value.snapshot!!.sessions.single().sessionId)
        next.reset()
        assertNull(cache.read("snapshot.json"))
    }
}
