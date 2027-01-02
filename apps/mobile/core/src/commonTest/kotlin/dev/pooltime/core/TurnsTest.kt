package dev.pooltime.core

import dev.pooltime.core.lists.Lists
import dev.pooltime.core.lists.Running
import dev.pooltime.core.lists.Said
import dev.pooltime.core.lists.Turn
import dev.pooltime.core.lists.TurnBox
import dev.pooltime.core.lists.Turns
import dev.pooltime.core.lists.held
import dev.pooltime.core.lists.turnBox
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsState
import io.ktor.client.engine.mock.respond
import io.ktor.http.HttpMethod
import io.ktor.http.HttpStatusCode
import io.ktor.http.content.TextContent
import io.ktor.http.headersOf
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import kotlin.test.AfterTest
import kotlin.test.BeforeTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Pausing an assistant, letting it go on and turning it off (#790). */
@OptIn(ExperimentalCoroutinesApi::class)
class TurnsTest {
    @BeforeTest
    fun main() = Dispatchers.setMain(UnconfinedTestDispatcher())

    @AfterTest
    fun reset() = Dispatchers.resetMain()

    private class Fleet(val scope: TestScope) {
        var running = "on"
        var rev = 1L

        /** The sessions its server says are its; null: an older server. */
        var its: List<String>? = listOf("a", "b")
        var setUp = true
        val sent = mutableListOf<Pair<String, String>>()
        var answer: Pair<HttpStatusCode, String>? = HttpStatusCode.OK to """{"rev":2}"""
        var gate: CompletableDeferred<Unit>? = null
        private val json = headersOf("Content-Type", "application/json")
        private val engine = testEngine(scope.testScheduler) { req ->
            val path = req.url.encodedPath.removePrefix("/fleet/v1")
            if (req.method != HttpMethod.Get) {
                sent += path to (req.body as TextContent).text
                gate?.await()
                val (status, text) = answer ?: error("no answer")
                return@testEngine respond(text, status, json)
            }
            val sessions = its?.takeIf { running != "off" }?.let { s -> ""","sessions":[${s.joinToString(",") { "\"$it\"" }}]""" }.orEmpty()
            val setup = if (setUp) ""","setup":{"state":"approved"}""" else ""
            if (path == "/lists") respond("""{"lists":[{"id":"shop","rev":$rev$sessions$setup}]}""", headers = json)
            else respond("""{"id":"shop","profile":"a","rev":$rev,"about":{"title":"shop","running":"$running","assistant":"shop-1"}$setup}""", headers = json)
        }
        private val api = FleetApi(engine, "https://fleet.example.lan:3470", "ptf_t")
        var snapshot = Snapshot(serverCapabilities = listOf(ServerCapability.LISTS))
        val state = MutableStateFlow(SessionsState(snapshot, Link.Live))
        val lists = Lists(state, scope.backgroundScope, { scope.testScheduler.currentTime }) { api }
        val turns = Turns(lists, scope.backgroundScope) { api }
        val list get() = lists.state.value.lists.single()
        val box get() = turnBox(list, snapshot, turns.state.value.going["shop"])
        val shows get() = held(lists.state.value.lists, turns.state.value.going).single().running
        val said get() = turns.state.value.said

        fun read() {
            lists.watch(list = true)
            scope.runCurrent()
        }

        fun works(vararg ids: String) {
            snapshot = snapshot.copy(sessions = ids.map { FleetSession(machine = "mini-1", sessionId = it, jobId = it, name = it, state = SessionState.Working) })
        }
    }

    @Test
    fun thereIsNoBoxWithAnOlderServer() = runTest {
        val f = Fleet(this)
        f.its = null
        f.read()
        assertNull(f.box)
    }

    @Test
    fun thereIsNoBoxForOneThatWasNotSetUp() = runTest {
        val f = Fleet(this)
        f.setUp = false
        f.read()
        assertNull(f.box)
    }

    /** The words are those of the terminal's box. */
    @Test
    fun eachChoiceSaysWhatItDoes() = runTest {
        val f = Fleet(this)
        f.works("a", "b")
        f.read()
        val box = f.box!!
        assertEquals(listOf(Turn.Pause, Turn.Off), box.choices)
        assertEquals("It starts, merges and removes nothing until you resume. The 2 sessions at work finish what they are doing. What its sessions ask you stands under Needs input.", box.does(Turn.Pause))
        assertEquals("It ends. Its 2 sessions become yours, and open pull requests stay open for you to merge. Nothing is deleted, and its list is kept.", box.does(Turn.Off))
    }

    @Test
    fun theWordsCountTheSessions() {
        val one = TurnBox("shop", "shop", paused = false, sessions = 1, atWork = 1)
        assertEquals("It starts, merges and removes nothing until you resume. The session at work finishes what it is doing. What its sessions ask you stands under Needs input.", one.does(Turn.Pause))
        assertEquals("It ends. Its session becomes yours, and open pull requests stay open for you to merge. Nothing is deleted, and its list is kept.", one.does(Turn.Off))
        val none = one.copy(sessions = 0, atWork = 0)
        assertEquals("It starts, merges and removes nothing until you resume.", none.does(Turn.Pause))
        assertEquals("It ends. Open pull requests stay open for you to merge. Nothing is deleted, and its list is kept.", none.does(Turn.Off))
        assertEquals("It ends: its session becomes yours, open pull requests stay open for you to merge, and nothing is deleted.", one.offAsks)
        assertEquals("It ends: open pull requests stay open for you to merge, and nothing is deleted.", none.offAsks)
        val paused = one.copy(paused = true)
        assertEquals(listOf(Turn.Resume, Turn.Off), paused.choices)
        assertEquals("It goes on where it was, with what you said and answered meanwhile.", paused.does(Turn.Resume))
    }

    /** The server's list has the new state before it answers: what showed stays until then. */
    @Test
    fun whatShowsStaysUntilTheServerAnswers() = runTest {
        val f = Fleet(this)
        f.read()
        f.gate = CompletableDeferred()
        assertTrue(f.turns.turn(f.box!!, Turn.Pause))
        f.running = "paused"
        f.rev = 2
        f.lists.reload()
        runCurrent()
        assertEquals("/lists/shop" to """{"running":"paused"}""", f.sent.single())
        assertEquals(Running.Paused, f.list.running)
        assertEquals(Running.On, f.shows)
        assertEquals(Turn.Pause, f.box!!.going)
        assertFalse(f.turns.turn(f.box!!, Turn.Off), "one is on its way")
        assertNull(f.said)
        f.gate!!.complete(Unit)
        runCurrent()
        assertEquals(Running.Paused, f.shows)
        assertNull(f.box!!.going)
        assertEquals(Said("The assistant for shop is paused.", trouble = false), f.said)
        f.turns.heard(f.said!!)
        assertNull(f.said)
    }

    /** The answer can be there before the list is read again: it doesn't flash back meanwhile. */
    @Test
    fun theNewStateShowsWithTheAnswer() = runTest {
        val f = Fleet(this)
        f.read()
        assertTrue(f.turns.turn(f.box!!, Turn.Off))
        runCurrent()
        assertEquals(1, f.list.rev)
        assertEquals(Running.Off, f.shows)
        assertEquals("The assistant for shop is off. Its 2 sessions are yours now.", f.said!!.text)
        f.running = "off"
        f.rev = 2
        f.lists.reload()
        runCurrent()
        assertEquals(emptyMap(), f.turns.state.value.going)
    }

    /** The server names no sessions of a list that is off, which it is before it answers. */
    @Test
    fun whileItIsTurnedOffTheMenuStays() = runTest {
        val f = Fleet(this)
        f.works("a", "b")
        f.read()
        f.gate = CompletableDeferred()
        val before = f.box!!
        f.turns.turn(before, Turn.Off)
        f.running = "off"
        f.rev = 2
        f.lists.reload()
        runCurrent()
        assertNull(f.list.sessions)
        assertEquals(before.copy(going = Turn.Off), f.box)
    }

    /** The list may not be read again for a while: the menu is of what it is by now, and works. */
    @Test
    fun afterTheAnswerTheMenuIsOfTheNewState() = runTest {
        val f = Fleet(this)
        f.read()
        f.turns.turn(f.box!!, Turn.Pause)
        runCurrent()
        assertEquals(1, f.list.rev)
        val box = turnBox(held(f.lists.state.value.lists, f.turns.state.value.going).single(), f.snapshot, f.turns.state.value.going["shop"])!!
        assertTrue(box.paused)
        assertTrue(f.turns.turn(box, Turn.Resume))
        runCurrent()
        assertEquals("""{"running":"on"}""", f.sent.last().second)
    }

    /** What didn't go as pressed is not lost to what came after it. */
    @Test
    fun whatTheyHaveNotSeenStays() = runTest {
        val f = Fleet(this)
        f.read()
        f.answer = HttpStatusCode.BadRequest to """{"error":"no"}"""
        f.turns.turn(f.box!!, Turn.Pause)
        runCurrent()
        f.answer = HttpStatusCode.OK to """{"rev":2}"""
        f.turns.turn(f.box!!, Turn.Pause)
        runCurrent()
        assertEquals("It is not paused: no.", f.said!!.text)
        f.turns.heard(f.said!!)
        assertEquals("The assistant for shop is paused.", f.said!!.text)
        f.turns.heard(f.said!!)
        assertNull(f.said)
    }

    @Test
    fun aMachineThatCouldNotIsSaid() = runTest {
        val f = Fleet(this)
        f.read()
        f.answer = HttpStatusCode.OK to """{"rev":2,"waits":"mini-1 is offline"}"""
        f.turns.turn(f.box!!, Turn.Pause)
        runCurrent()
        assertEquals(Said("The assistant for shop is paused, but not stopped yet: mini-1 is offline.", trouble = true), f.said)
        f.running = "paused"
        f.rev = 2
        f.lists.reload()
        runCurrent()
        f.turns.heard(f.said!!)
        f.turns.turn(f.box!!, Turn.Resume)
        runCurrent()
        assertEquals("The assistant for shop goes on as soon as it can: mini-1 is offline.", f.said!!.text)
    }

    @Test
    fun aRefusalIsSaidAndNothingChanges() = runTest {
        val f = Fleet(this)
        f.read()
        f.answer = HttpStatusCode.BadRequest to """{"error":"it is off already"}"""
        f.turns.turn(f.box!!, Turn.Off)
        runCurrent()
        assertEquals(Said("It is not turned off: it is off already.", trouble = true), f.said)
        assertEquals(Running.On, f.shows)
        f.turns.heard(f.said!!)
        f.answer = null
        f.turns.turn(f.box!!, Turn.Pause)
        runCurrent()
        assertEquals(Said("No answer from the fleet server. Its row says whether it is so.", trouble = true), f.said)
        assertEquals(emptyMap(), f.turns.state.value.going)
    }
}
