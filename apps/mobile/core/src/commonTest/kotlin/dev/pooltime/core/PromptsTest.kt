package dev.pooltime.core

import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.notify.alertOf
import dev.pooltime.core.prompt.PromptNote
import dev.pooltime.core.prompt.PromptStep
import dev.pooltime.core.prompt.Prompts
import dev.pooltime.core.prompt.SessionPrompts
import dev.pooltime.core.prompt.atPrompt
import dev.pooltime.core.prompt.outcomeOf
import dev.pooltime.core.prompt.takenLine
import dev.pooltime.core.prompt.withoutCall
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.PermissionPrompt
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsState
import io.ktor.client.engine.mock.respond
import io.ktor.client.engine.mock.toByteArray
import io.ktor.client.network.sockets.ConnectTimeoutException
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpMethod
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.Job
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/**
 * Allow and Deny of a session's permission prompt: for exactly what was on screen, once, at once or
 * not at all, and never more said of it than is known.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class PromptsTest {
    /** The screen that shows a prompt. */
    private val screen = Any()

    private class P(val id: String, val digest: String = "d-$id", val more: String = "", val allowable: Boolean = true)

    /** A server with a session `s1` that stands at [prompts]. */
    private inner class Fleet(val scope: TestScope, vararg ids: String = arrayOf("p1")) {
        var prompts = ids.map { P(it) }

        /** What its row lists, when that isn't what waits. */
        var hooks: List<String>? = null
        var gets = 0
        val posts = mutableListOf<String>()
        var getStatus = HttpStatusCode.OK

        /** The answer to an answer; null: the connection breaks, with [breaks]. */
        var reply: Pair<HttpStatusCode, String>? = HttpStatusCode.OK to """{"ok":true}"""
        var breaks: Exception = IllegalStateException("connection reset")
        var takes = 0L
        private val json = headersOf(HttpHeaders.ContentType, "application/json")
        private val engine = testEngine(scope.testScheduler) { req ->
            assertEquals("/fleet/v1/sessions/s1/prompt", req.url.encodedPath)
            if (req.method == HttpMethod.Get) {
                gets++
                respond(if (getStatus == HttpStatusCode.OK) body() else """{"error":"away"}""", getStatus, json)
            } else {
                posts += req.body.toByteArray().decodeToString()
                delay(takes)
                val (status, text) = reply ?: throw breaks
                respond(text, status, json)
            }
        }
        private fun body() = """{"prompts":[${prompts.joinToString(",") { """{"id":"${it.id}","digest":"${it.digest}","tool":"Bash","new":1,"input":[{"name":"command","type":"string","text":"git push","length":8,"lines":1}],"cwd":"/home/user/shop","asked_at":5,"allowable":${it.allowable}${it.more}}""" }}]}"""
        private val api = FleetApi(engine, "https://fleet.example.lan:3470", "ptf_t")
        private val driver = testDriver()
        private fun running() = CoroutineScope(scope.backgroundScope.coroutineContext + Job(scope.backgroundScope.coroutineContext[Job]))
        private var app = running()
        var drafts = DraftStore(driver, app)
        var caps = listOf(Capability.PROMPT_ANSWERS)
        var serverCaps = listOf(ServerCapability.PROMPT_ANSWERS)
        var state = SessionState.Blocked
        var status = SessionStatus.Waiting
        var waitingFor: String? = "permission prompt"
        var machineAway = false
        fun row() = FleetSession("mini-2", "s1", "j1", name = "Shop: cards", state = state, status = status, waitingFor = waitingFor, promptHooks = hooks ?: prompts.map { it.id })
        private fun snapshot() = Snapshot(
            listOf(MachineInfo("mini-2", online = !machineAway, capabilities = caps)), if (machineAway) emptyList() else listOf(row()),
            serverCapabilities = serverCaps, offlineSessions = if (machineAway) listOf(row()) else emptyList(),
        )
        // Each says when it came, so none is the same as the one before.
        private var pushes = 0L
        private fun state(link: Link) = SessionsState(snapshot(), link, updatedAt = ++pushes)
        private val fleet = MutableStateFlow(state(Link.Live))
        fun push(link: Link = Link.Live) {
            fleet.value = state(link)
            scope.runCurrent()
        }
        var store = store()
        private fun store() = Prompts(fleet, { api }, drafts, app) { scope.testScheduler.currentTime }

        fun open() = apply {
            store.watch("s1")
            scope.runCurrent()
        }

        fun restart() {
            drafts.flush()
            app.cancel()
            app = running()
            drafts = DraftStore(driver, app)
            store = store()
            open()
        }

        val ui: SessionPrompts get() = store.of("s1").value
        val first get() = ui.first!!

        fun show(id: String = "p1") = prompts.first { it.id == id }.digest.let {
            store.shown("s1", id, it, screen)
            store.saw("s1", id, it, listOf(1L), listOf(1L))
        }

        /** It came on screen, whole, and stood there long enough. */
        fun read(id: String = "p1") {
            show(id)
            scope.advanceTimeBy(Prompts.SETTLE_MS + 1)
        }
        fun allow(id: String = "p1", digest: String = "d-$id") = store.allow("s1", id, digest).also { scope.runCurrent() }
        fun deny(id: String = "p1", words: String = "") = store.deny("s1", id, "d-$id", words).also { scope.runCurrent() }
        fun said() = outcomeOf(first, "mini-2", row().takeIf { fleet.value.link == Link.Live })!!

        /** The session has gone on. */
        fun works() {
            prompts = emptyList()
            state = SessionState.Working
            status = SessionStatus.Busy
            waitingFor = null
            push()
        }
    }

    @Test
    fun anAllowGoesToThePromptOnScreenOnce() = runTest {
        val f = Fleet(this, "p1", "p2").open()
        assertEquals(listOf("p1", "p2"), f.ui.items.map { it.id })
        assertTrue(f.ui.here && f.ui.stands && !f.ui.offline)
        f.read()
        f.takes = 1_000
        assertTrue(f.allow())
        assertEquals(PromptStep.Sending, f.first.step)
        assertFalse(f.allow(), "a second time")
        assertFalse(f.deny())
        // Whatever the list says meanwhile, its own answer decides.
        f.prompts = listOf(P("p1", digest = "other"), P("p2"))
        f.store.retry("s1")
        runCurrent()
        assertEquals(PromptStep.Sending, f.first.step)
        advanceTimeBy(1_001)
        assertEquals(listOf("""{"id":"p1","digest":"d-p1","decision":"allow"}"""), f.posts)
        assertEquals(listOf("p2"), f.ui.items.map { it.id }, "the next one comes")
        assertEquals("Allowed", takenLine(f.ui.taken!!, null, f.row()))
        // The row still lists it for a moment, and so does what waits there: it doesn't come back.
        f.push()
        f.store.retry("s1")
        runCurrent()
        assertEquals(listOf("p2"), f.ui.items.map { it.id })
        advanceTimeBy(Prompts.TAKEN_MS)
        assertNull(f.ui.taken)
        advanceTimeBy(600_000)
        assertEquals(1, f.posts.size)
    }

    @Test
    fun itWorksAgainOnlyOnceItsRowSaysSo() = runTest {
        val f = Fleet(this).open()
        f.read()
        f.allow()
        assertEquals("Shop: cards allowed", takenLine(f.ui.taken!!, "Shop: cards", f.row()))
        assertFalse(f.ui.stands, "the row is a moment behind")
        f.works()
        assertEquals("Shop: cards allowed, it runs", takenLine(f.ui.taken!!, "Shop: cards", f.row()))
    }

    @Test
    fun nothingGoesInTheFirstHalfSecond() = runTest {
        val f = Fleet(this).open()
        assertFalse(f.allow(), "it isn't on screen at all")
        f.show()
        assertFalse(f.allow() || f.deny())
        advanceTimeBy(Prompts.SETTLE_MS - 1)
        assertFalse(f.first.ready)
        assertFalse(f.allow() || f.deny())
        advanceTimeBy(2)
        assertTrue(f.first.ready)
        // Off the screen again (folded, say), and back.
        f.store.hidden("s1", screen)
        assertFalse(f.allow() || f.deny())
        f.show()
        assertFalse(f.allow() || f.deny())
        advanceTimeBy(Prompts.SETTLE_MS + 1)
        assertTrue(f.allow())
    }

    @Test
    fun allowNeedsTheLastLine() = runTest {
        val f = Fleet(this).open()
        f.store.shown("s1", "p1", "d-p1", screen)
        advanceTimeBy(1_000)
        assertFalse(f.allow())
        f.store.saw("s1", "p1", "another", listOf(1L), listOf(1L))
        assertFalse(f.allow(), "another one's")
        assertEquals(0, f.posts.size)
        f.store.saw("s1", "p1", "d-p1", listOf(1L), listOf(1L))
        assertTrue(f.allow())
    }

    @Test
    fun whatIsNotWholeCantBeAllowed() = runTest {
        val f = Fleet(this)
        f.prompts = listOf(P("p1", allowable = false, more = ""","gap":"cut""""))
        f.open().read()
        assertFalse(f.allow())
        assertTrue(f.deny())
        assertEquals(listOf("""{"id":"p1","digest":"d-p1","decision":"deny"}"""), f.posts)
        // One that doesn't say so isn't either.
        assertFalse(FleetJson.decodeFromString(PermissionPrompt.serializer(), """{"id":"p"}""").allowable)
    }

    @Test
    fun aPromptThatChangesIsReadAnew() = runTest {
        val f = Fleet(this).open()
        f.read()
        f.prompts = listOf(P("p1", digest = "other"))
        f.store.retry("s1")
        runCurrent()
        assertEquals(PromptNote.Changed, f.first.note)
        assertFalse(f.first.readAll || f.first.ready)
        assertFalse(f.allow(), "what was on screen before")
        f.store.saw("s1", "p1", "other", listOf(1L), listOf(1L))
        assertFalse(f.allow(digest = "other"), "too soon")
        f.prompts = listOf(P("p1", digest = "third"))
        f.store.retry("s1")
        advanceTimeBy(1_000)
        assertFalse(f.allow(digest = "third"), "its end wasn't seen")
        f.store.saw("s1", "p1", "third", listOf(1L), listOf(1L))
        assertFalse(f.allow(), "for the one that was there first")
        assertTrue(f.allow(digest = "third"))
        assertEquals(listOf("""{"id":"p1","digest":"third","decision":"allow"}"""), f.posts)
    }

    @Test
    fun offlineNothingGoesNotEvenLater() = runTest {
        val f = Fleet(this).open()
        f.read()
        f.push(Link.Reconnecting(null))
        assertTrue(f.ui.offline)
        assertFalse(f.allow() || f.deny())
        f.push(Link.Connecting)
        assertFalse(f.allow(), "not yet back")
        f.push()
        advanceTimeBy(600_000)
        f.machineAway = true
        f.push()
        assertTrue(f.ui.offline)
        assertFalse(f.allow())
        f.machineAway = false
        f.push()
        f.restart()
        advanceTimeBy(600_000)
        assertEquals(0, f.posts.size, "nor after the app starts again")
    }

    @Test
    fun withoutTheCapabilityThereIsOnlyTheWayToTheSession() = runTest {
        for ((machine, server) in listOf(false to true, true to false)) {
            val f = Fleet(this)
            // The earlier form lacks marks.
            if (!machine) f.caps = listOf("prompt_answers")
            if (!server) f.serverCaps = listOf("prompt_answers")
            f.push()
            f.open()
            assertTrue(f.ui.stands && !f.ui.here && f.ui.items.isEmpty())
            assertEquals(0, f.gets, "what it asks isn't even read")
        }
        // Nor for one whose hook doesn't wait.
        val f = Fleet(this)
        f.hooks = emptyList()
        f.push()
        f.open()
        assertTrue(f.ui.stands && !f.ui.here)
        assertEquals(0, f.gets)
        // It went while the prompt was on screen.
        val g = Fleet(this).open()
        g.read()
        g.caps = emptyList()
        g.push()
        assertFalse(g.allow() || g.deny())
        assertEquals(0, g.posts.size)
        assertEquals("prompt_answers_2", Capability.PROMPT_ANSWERS)
    }

    @Test
    fun noReplyIsUnsureAndIsAskedAfter() = runTest {
        for (how in listOf<Fleet.() -> Unit>({ reply = null }, { reply = HttpStatusCode.GatewayTimeout to """{"error":"x","code":"unsure"}""" }, { reply = HttpStatusCode.OK to "{}" }, { reply = HttpStatusCode.BadGateway to "<html>" }, { takes = 200_000 })) {
            val f = Fleet(this).open()
            f.read()
            f.how()
            val before = f.gets
            f.getStatus = HttpStatusCode.BadGateway
            assertTrue(f.allow())
            advanceTimeBy(FleetApi.COMMAND_TIMEOUT + 1)
            assertEquals(PromptStep.Checking, f.first.step)
            assertFalse(f.allow())
            f.getStatus = HttpStatusCode.OK
            advanceTimeBy(30_000)
            assertTrue(f.gets > before)
            // Still there: its owner may answer again, and it never goes by itself.
            assertEquals(PromptStep.Open to PromptNote.NoReply, f.first.step to f.first.note)
            assertEquals("Allow sent, not confirmed. It still asks.", f.said())
            advanceTimeBy(600_000)
            assertEquals(1, f.posts.size)
            f.works()
            assertEquals("It was answered already, maybe by you.", f.said())
        }
    }

    @Test
    fun whenItIsGoneAfterNoReplyNobodyKnows() = runTest {
        val f = Fleet(this).open()
        f.read()
        f.reply = null
        f.takes = 100
        f.allow()
        f.prompts = emptyList()
        advanceTimeBy(200)
        assertEquals(PromptStep.Over, f.first.step)
        assertEquals("It no longer waits here. Your Allow may have counted.", f.said())
        // Another one, whose row had dropped it before the connection broke.
        val g = Fleet(this).open()
        g.read()
        g.reply = null
        g.takes = 100
        g.deny()
        g.works()
        assertEquals(PromptStep.Sending, g.first.step, "its own answer decides")
        advanceTimeBy(200)
        assertEquals("It was answered already, maybe by you.", g.said())
    }

    @Test
    fun aReplyLostWithTheStreamIsFoundOutOnceItIsBack() = runTest {
        val f = Fleet(this).open()
        f.read()
        f.reply = null
        f.getStatus = HttpStatusCode.BadGateway
        f.allow()
        f.push(Link.Reconnecting(null))
        assertEquals("No reply came. Looking what waits there now…", f.said())
        advanceTimeBy(60_000)
        f.works()
        assertEquals(PromptStep.Over, f.first.step)
        assertTrue(f.first.unsure)
    }

    @Test
    fun aRefusalSaysWhatIsKnown() = runTest {
        fun after(status: Int, code: String?, gone: Boolean = false): Fleet {
            val f = Fleet(this).open()
            f.read()
            f.reply = HttpStatusCode.fromValue(status) to """{"error":"words of the server"${code?.let { ""","code":"$it"""" }.orEmpty()}}"""
            f.takes = 10
            f.allow()
            if (gone) f.works()
            advanceTimeBy(20)
            return f
        }
        val open = listOf(
            Triple(409, "offline", "Not sent: mini-2 can’t be reached."),
            Triple(404, "offline", "Not sent: mini-2 can’t be reached."),
            Triple(409, "moving", "Not taken: the session is moving to another machine."),
            Triple(409, "unsupported", "Not taken: mini-2 takes no answers from here."),
            Triple(409, "not_whole", "Not taken: not all of it was shown here."),
            Triple(404, null, "Not taken: no machine has the session now."),
            Triple(400, null, "Not taken: the server refused it."),
            Triple(403, null, "Not taken: the server refused it."),
        )
        for ((status, code, text) in open) {
            val f = after(status, code)
            assertEquals(text, f.said())
            assertEquals(PromptStep.Open, f.first.step, text)
            // Its buttons are back under the finger: not at once.
            assertFalse(f.first.ready)
            assertFalse(f.allow())
            advanceTimeBy(600_000)
            assertEquals(1, f.posts.size, text)
        }
        val over = listOf(
            "answered_first" to "It was answered already, yours was not used.",
            "moved_on" to "It no longer waits here, yours was not used.",
            "no_hook" to "Not taken: answer it in the session.",
        )
        // Also where the list read right after still has it.
        for ((code, text) in over) for (gone in listOf(true, false)) {
            val f = after(409, code, gone)
            assertEquals(text, f.said())
            assertEquals(PromptStep.Over, f.first.step)
            assertFalse(f.allow())
        }
    }

    @Test
    fun aSecondAnswerRefusedMayHaveLostToTheFirst() = runTest {
        val f = Fleet(this).open()
        f.read()
        f.reply = null
        f.allow()
        advanceTimeBy(1_000)
        assertEquals(PromptNote.NoReply, f.first.note)
        f.reply = HttpStatusCode.Conflict to """{"error":"x","code":"answered_first"}"""
        assertTrue(f.allow())
        assertEquals("It was answered already, maybe by you.", f.said())
        val g = Fleet(this).open()
        g.read()
        g.reply = null
        g.deny()
        advanceTimeBy(1_000)
        g.reply = HttpStatusCode.Conflict to """{"error":"x","code":"moved_on"}"""
        assertTrue(g.allow())
        assertEquals("It no longer waits here. Your Deny may have counted.", g.said())
    }

    /** The screen is left, for long enough, and opened again. */
    private fun TestScope.leaveAndReturn(f: Fleet) {
        f.store.hidden("s1", screen)
        f.store.unwatch("s1")
        advanceTimeBy(Prompts.LEAVE_MS + 1)
        f.open()
    }

    @Test
    fun anAnswerWithoutAReplyIsRemembered() = runTest {
        val away = HttpStatusCode.Conflict to """{"error":"x","code":"offline"}"""
        for (back in listOf<(Fleet) -> Unit>({ leaveAndReturn(it) }, { it.restart() })) {
            val f = Fleet(this).open()
            f.read()
            f.reply = null
            f.allow()
            assertEquals(PromptNote.NoReply, f.first.note)
            back(f)
            assertEquals("Allow sent, not confirmed. It still asks.", f.said())
            // Another one that surely had no effect doesn't take its place.
            f.read()
            f.reply = away
            assertTrue(f.deny())
            assertEquals("Your Allow may have counted. This Deny was not sent: mini-2 can’t be reached.", f.said())
            back(f)
            f.read()
            f.works()
            assertEquals("It was answered already, maybe by you.", f.said())
        }
        // Both, and it may still stand there.
        val g = Fleet(this).open()
        g.read()
        g.reply = null
        g.allow()
        advanceTimeBy(1_000)
        g.deny()
        g.hooks = emptyList()
        g.push()
        assertEquals("It no longer waits here. Your Allow and your Deny may have counted.", g.said())
        // It asks for something else by now.
        val c = Fleet(this).open()
        c.read()
        c.reply = null
        c.allow()
        c.prompts = listOf(P("p1", digest = "other"))
        c.store.retry("s1")
        runCurrent()
        assertEquals("It asks for something else now. Your Allow may have counted.", c.said())
        // What is known to have had no effect is not remembered, nor one that was taken.
        val h = Fleet(this).open()
        h.read()
        h.reply = away
        h.allow()
        h.restart()
        assertNull(outcomeOf(h.first, "y", h.row()))
        h.read()
        h.reply = HttpStatusCode.OK to """{"ok":true}"""
        h.allow()
        h.drafts.flush()
        assertEquals(emptyList(), h.drafts.keys())
    }

    @Test
    fun anAnswerUnderWayWhenTheAppStoppedMayHaveArrived() = runTest {
        val f = Fleet(this).open()
        f.read()
        f.takes = 60_000
        f.allow()
        f.restart()
        assertEquals("Allow sent, not confirmed. It still asks.", f.said())
        assertEquals(listOf("""[{"id":"p1","allow":true}]"""), f.drafts.keys().map { f.drafts.load(it).text }, "and nothing of what it asked")
        f.read()
        f.works()
        assertEquals("It was answered already, maybe by you.", f.said())
        assertEquals(1, f.posts.size)
    }

    @Test
    fun lookingAfterALostReplyEnds() = runTest {
        // The machine drops the prompt as it takes the answer; its reply is lost, before or after its row says so.
        for (first in listOf(true, false)) {
            val f = Fleet(this).open()
            f.read()
            f.reply = null
            f.takes = 100
            f.getStatus = HttpStatusCode.Conflict
            f.allow()
            if (first) f.works()
            advanceTimeBy(200)
            if (!first) {
                assertEquals(PromptStep.Checking, f.first.step)
                f.works()
            }
            assertEquals(PromptStep.Over, f.first.step, "at once")
            f.push()
            f.push()
            assertEquals(PromptStep.Over, f.first.step)
            assertEquals("It was answered already, maybe by you.", f.said())
        }
    }

    @Test
    fun twoScreensMayShowIt() = runTest {
        // The new one is there before the old one goes.
        val f = Fleet(this).open()
        f.read()
        val other = Any()
        f.store.shown("s1", "p1", "d-p1", other)
        assertFalse(f.first.ready || f.allow(), "it came just now")
        advanceTimeBy(Prompts.SETTLE_MS / 2)
        f.store.hidden("s1", screen)
        advanceTimeBy(Prompts.SETTLE_MS / 2 + 1)
        assertTrue(f.first.ready)
        // And the other way round: back to the one that was there all the time.
        f.store.shown("s1", "p1", "d-p1", screen)
        advanceTimeBy(Prompts.SETTLE_MS + 1)
        f.store.hidden("s1", screen)
        assertFalse(f.first.ready || f.allow())
        advanceTimeBy(Prompts.SETTLE_MS + 1)
        assertTrue(f.allow())
    }

    @Test
    fun allOfItHasToBeSeen() = runTest {
        val f = Fleet(this).open()
        f.store.shown("s1", "p1", "d-p1", screen)
        advanceTimeBy(1_000)
        val all = (1L..5L).toList()
        f.store.saw("s1", "p1", "d-p1", listOf(1, 2), all)
        f.store.saw("s1", "p1", "d-p1", listOf(5), all)
        assertFalse(f.first.readAll || f.allow())
        assertEquals(listOf(true, true, false, false, true), all.map { f.first.saw(it) })
        f.store.saw("s1", "p1", "d-p1", listOf(3, 4), all)
        assertTrue(f.allow())
    }

    /** On one screen all was read but a line that the other one doesn't have: there nothing is new, and it is all. */
    @Test
    fun whatWasReadOnAnotherScreenCountsWhereThatIsAll() = runTest {
        val f = Fleet(this).open()
        f.store.shown("s1", "p1", "d-p1", screen)
        advanceTimeBy(1_000)
        f.store.saw("s1", "p1", "d-p1", listOf(1, 2, 3), listOf(1, 2, 3, 9))
        assertFalse(f.first.readAll || f.allow())
        f.store.saw("s1", "p1", "d-p1", listOf(1), listOf(1, 2, 3, 4))
        assertFalse(f.first.readAll || f.allow(), "nothing new, and not all")
        f.store.saw("s1", "p1", "d-p1", listOf(1), listOf(1, 2, 3))
        assertTrue(f.first.readAll && f.allow())
    }

    @Test
    fun withNothingToSeeNothingWasRead() = runTest {
        val f = Fleet(this).open()
        f.store.shown("s1", "p1", "d-p1", screen)
        advanceTimeBy(1_000)
        f.store.saw("s1", "p1", "d-p1", emptyList(), emptyList())
        assertFalse(f.first.readAll || f.allow())
    }

    @Test
    fun whatComesOnScreenAfterAllWasReadIsTakenDownToo() = runTest {
        val f = Fleet(this).open()
        f.store.shown("s1", "p1", "d-p1", screen)
        f.store.saw("s1", "p1", "d-p1", listOf(1), listOf(1))
        val before = f.first
        assertTrue(before.readAll)
        assertFalse(before.saw(-5))
        f.store.saw("s1", "p1", "d-p1", listOf(1, -5), listOf(1, -5))
        assertTrue(f.first !== before && f.first.saw(-5), "and the screen hears of it")
    }

    @Test
    fun aScreenLeftWhileItIsSentKeepsNothingOfTheCall() = runTest {
        fun texts(f: Fleet) = f.ui.items.sumOf { it.prompt.input.size }
        val f = Fleet(this).open()
        f.read()
        f.takes = 5_000
        f.reply = HttpStatusCode.Conflict to """{"error":"x","code":"offline"}"""
        f.allow()
        f.store.hidden("s1", screen)
        f.store.unwatch("s1")
        advanceTimeBy(Prompts.LEAVE_MS + 1)
        assertEquals(0, texts(f))
        // Back while it is still under way: it is known to be, and can't be answered again.
        f.open()
        assertEquals(PromptStep.Sending to 1, f.first.step to texts(f))
        assertFalse(f.first.readAll)
        f.read()
        assertFalse(f.allow() || f.deny())
        f.store.hidden("s1", screen)
        f.store.unwatch("s1")
        advanceTimeBy(6_000)
        assertEquals(0, texts(f))
        assertTrue(f.ui.items.isEmpty() && f.ui.stands)
        f.open()
        assertEquals("Not sent: mini-2 can’t be reached.", f.said())
        assertEquals(1, texts(f))
        assertFalse(f.allow(), "it isn't read yet")
        // Failed within the second after it was left.
        val e = Fleet(this).open()
        e.read()
        e.takes = 500
        e.reply = f.reply
        e.allow()
        e.store.hidden("s1", screen)
        e.store.unwatch("s1")
        advanceTimeBy(5_000)
        e.open()
        assertEquals(PromptNote.MachineAway, e.first.note)
        val g = Fleet(this).open()
        g.read()
        g.takes = 500
        g.reply = null
        g.allow()
        g.store.hidden("s1", screen)
        g.store.unwatch("s1")
        advanceTimeBy(600)
        assertEquals(0, texts(g))
        assertEquals(1, g.gets)
        val before = g.gets
        advanceTimeBy(60_000)
        assertEquals(before, g.gets, "and nothing is read while nobody watches")
        g.works()
        g.open()
        assertEquals("It was answered already, maybe by you.", g.said())
    }

    @Test
    fun withoutAConnectionNothingWasSent() = runTest {
        val f = Fleet(this).open()
        f.read()
        f.reply = null
        f.breaks = ConnectTimeoutException("no way")
        f.allow()
        assertEquals(PromptStep.Open to PromptNote.NotSent, f.first.step to f.first.note)
        advanceTimeBy(600_000)
        assertEquals(1, f.posts.size)
    }

    @Test
    fun answeredElsewhereStaysWithoutItsChoices() = runTest {
        val f = Fleet(this, "p1", "p2").open()
        f.read()
        f.prompts = listOf(P("p2"))
        f.push()
        assertEquals(listOf("p1", "p2"), f.ui.items.map { it.id }, "the next one doesn't take its place")
        assertEquals(PromptStep.Over, f.first.step)
        assertTrue(f.first.prompt.input.isEmpty(), "a line says so: what it asked is let go")
        assertFalse(f.allow())
        // It stands at the next one now, so nobody knows.
        assertEquals("It no longer waits here. Look in the session.", f.said())
        f.works()
        assertEquals("It was answered already.", f.said())
        f.store.close("s1", "p1")
        assertEquals(emptyList(), f.ui.items, "p2, which was never on screen, is gone too")
    }

    @Test
    fun onlyWhatWasOnScreenStays() = runTest {
        val f = Fleet(this).open()
        f.read()
        f.works()
        f.store.hidden("s1", screen)
        // Laid out anew.
        f.store.shown("s1", "p1", "d-p1", screen)
        advanceTimeBy(1_000)
        assertEquals(1, f.ui.items.size)
        f.store.hidden("s1", screen)
        advanceTimeBy(1_000)
        assertFalse(f.ui.any)
    }

    @Test
    fun aSubagentsPromptIsNeverSaidToBeAnswered() = runTest {
        val f = Fleet(this)
        f.prompts = listOf(P("p1", more = ""","agent":"general-purpose""""))
        f.open().read()
        f.works()
        assertEquals("It no longer waits here. Look in the session.", f.said())
    }

    @Test
    fun oneNotListedYetIsNotOver() = runTest {
        val f = Fleet(this)
        f.hooks = listOf("p1")
        f.prompts = listOf(P("p1"), P("p2"))
        f.open()
        f.read()
        f.read("p2")
        f.caps = f.caps + "another"
        f.push()
        assertEquals(listOf(PromptStep.Open, PromptStep.Open), f.ui.items.map { it.step })
    }

    @Test
    fun wordsForADenyStayUntilTheyArrived() = runTest {
        val f = Fleet(this).open()
        f.read()
        f.store.type("s1", "p1", "line 23 deletes ")
        assertFalse(f.allow(), "no Allow while they type")
        assertFalse(f.deny(), "nor a Deny that drops the words")
        f.restart()
        assertEquals("line 23 deletes ", f.first.words)
        f.read()
        f.reply = HttpStatusCode.Conflict to """{"error":"x","code":"offline"}"""
        assertTrue(f.deny(words = f.first.words))
        assertEquals("line 23 deletes ", f.first.words, "not taken: they are still there")
        f.reply = HttpStatusCode.OK to """{"ok":true}"""
        advanceTimeBy(1_000)
        assertTrue(f.deny(words = f.first.words))
        assertEquals("""{"id":"p1","digest":"d-p1","decision":"deny","words":"line 23 deletes"}""", f.posts.last())
        assertEquals("Denied, with your words", takenLine(f.ui.taken!!, null, null))
        assertEquals("", f.drafts.load(DraftKeys.prompt("s1")).text)
    }

    @Test
    fun wordsOutliveTheirPrompt() = runTest {
        val f = Fleet(this).open()
        f.read()
        f.store.type("s1", "p1", "why now?")
        f.works()
        f.store.hidden("s1", screen)
        advanceTimeBy(1_000)
        assertEquals("why now?", f.first.words, "kept, though it isn't on screen")
        // Also when it wasn't as the prompt went.
        val g = Fleet(this).open()
        g.read()
        g.store.type("s1", "p1", "not yet")
        g.store.hidden("s1", screen)
        advanceTimeBy(1_000)
        g.works()
        assertEquals("not yet", g.first.words)
        f.restart()
        assertNull(f.ui.first)
        assertEquals("why now?" to false, f.ui.left!!.let { it.words to it.sent })
        assertTrue(f.ui.any)
        f.store.close("s1", null)
        assertFalse(f.ui.any)
        f.restart()
        assertFalse(f.ui.any)
    }

    @Test
    fun wordsUnderWayWhenTheAppStoppedMayHaveArrived() = runTest {
        val f = Fleet(this).open()
        f.read()
        f.takes = 60_000
        f.store.type("s1", "p1", "why now?")
        assertTrue(f.deny(words = "why now?"))
        f.prompts = emptyList()
        f.push()
        f.restart()
        assertEquals(true, f.ui.left!!.sent)
        assertEquals(1, f.posts.size, "and they aren't sent again")
    }

    @Test
    fun tooManyWordsDontGo() = runTest {
        val f = Fleet(this).open()
        f.read()
        assertFalse(f.deny(words = "x".repeat(2001)))
        assertTrue(f.deny(words = " " + "😀".repeat(2000) + "\n"), "counted as the server does")
    }

    @Test
    fun anAnswerGoesOnWhenItsScreenIsLeft() = runTest {
        val f = Fleet(this).open()
        f.read()
        f.takes = 1_000
        f.reply = null
        f.allow()
        f.store.hidden("s1", screen)
        f.store.unwatch("s1")
        advanceTimeBy(2_000)
        f.works()
        f.open()
        // Seen as still there right after, then gone: nothing is claimed of it either way.
        assertTrue(f.ui.first == null || f.first.unsure)
        // One that didn't arrive is known when they are back.
        val e = Fleet(this).open()
        e.read()
        e.takes = 3_000
        e.reply = HttpStatusCode.ServiceUnavailable to """{"error":"away","code":"offline"}"""
        e.allow()
        e.store.hidden("s1", screen)
        e.store.unwatch("s1")
        advanceTimeBy(Prompts.LEAVE_MS + 500)
        assertEquals(PromptStep.Sending, e.first.step)
        e.open()
        advanceTimeBy(2_000)
        assertEquals(PromptNote.MachineAway, e.first.note)
        // One that was taken leaves nothing in memory.
        val g = Fleet(this).open()
        g.read()
        g.takes = 1_000
        g.allow()
        g.store.unwatch("s1")
        assertEquals(1, g.ui.items.size)
        advanceTimeBy(1_002)
        assertTrue(g.ui.items.isEmpty() && g.ui.taken == null)
        // Nor does one that is left while it waits.
        val h = Fleet(this).open()
        h.read()
        h.store.hidden("s1", screen)
        h.store.unwatch("s1")
        // The screen is only made anew: it goes on where it was, and settles again.
        advanceTimeBy(Prompts.LEAVE_MS / 2)
        h.open()
        assertTrue(h.first.readAll && !h.first.ready)
        advanceTimeBy(Prompts.LEAVE_MS + 1)
        assertEquals(1, h.ui.items.size)
        h.store.unwatch("s1")
        advanceTimeBy(Prompts.LEAVE_MS + 1)
        assertTrue(h.ui.items.isEmpty())
        h.open()
        assertFalse(h.first.readAll)
    }

    @Test
    fun itSaysWhenItCouldntBeRead() = runTest {
        val f = Fleet(this)
        f.getStatus = HttpStatusCode.BadGateway
        f.open()
        assertTrue(f.ui.failed && f.ui.stands)
        f.getStatus = HttpStatusCode.OK
        advanceTimeBy(3_000)
        assertFalse(f.ui.failed)
        assertEquals(1, f.ui.items.size)
    }

    @Test
    fun whatACallSaysIsNeverRepeated() = runTest {
        val f = Fleet(this).open()
        f.read()
        assertFalse("git push" in "${f.ui} ${f.first} ${f.first.prompt} ${f.first.prompt.input}")
        f.store.type("s1", "p1", "no")
        f.drafts.flush()
        for (k in f.drafts.keys()) assertFalse("git push" in f.drafts.load(k).text, k)
        // Also not by an error about an answer that can't be read.
        val broken = FleetApi(testEngine(testScheduler) { respond("""{"prompts":[{"id":"p","tool":["git push"]}]}""") }, "https://x", "t")
        val e = assertFailsWith<ApiError.Decode> { broken.prompts("s1") }
        assertFalse("git push" in e.stackTraceToString())
    }

    @Test
    fun aRowSaysOnlyTheToolWhereOthersMayRead() {
        val call = "approve Bash: git push --force\norigin"
        val s = FleetSession("mini-2", "s1", name = "Shop: cards", state = SessionState.Blocked, status = SessionStatus.Waiting, waitingFor = "permission prompt", needs = call, detail = call, promptHooks = listOf("p1"))
        assertEquals("Asks for a permission: Bash", alertOf(s).body)
        assertEquals("Asks for a permission: Bash", alertOf(s.copy(promptHooks = emptyList())).body)
        assertEquals("approve Bash" to null, withoutCall(s).let { it.needs to it.detail })
        assertEquals("approve Bash", withoutCall(s.copy(state = SessionState.Working, status = SessionStatus.Busy, promptHooks = emptyList())).needs)
        assertEquals("approval", withoutCall(s.copy(needs = "run git push?")).needs)
        val question = s.copy(promptHooks = emptyList(), dialog = "t1", waitingFor = "dialog", needs = "answer: Which permission model? (A / B)", detail = null)
        assertEquals(question, withoutCall(question))
        assertFalse(atPrompt(question))
        assertTrue("permission model" in alertOf(question).body)
        assertFalse(atPrompt(s.copy(promptHooks = emptyList(), needs = "approve plan")))
        assertTrue(atPrompt(s.copy(promptHooks = emptyList(), needs = "approve Bash: terraform plan")))
    }
}
