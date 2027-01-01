package dev.pooltime.core

import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.ActivityKind
import dev.pooltime.core.proto.Activity
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.lists.GivenStep
import dev.pooltime.core.lists.ListAnswers
import dev.pooltime.core.lists.Lists
import dev.pooltime.core.lists.OnLists
import dev.pooltime.core.lists.OwnerList
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsState
import io.ktor.client.engine.mock.respond
import io.ktor.client.engine.mock.toByteArray
import io.ktor.http.HttpMethod
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** What the owner answers and says on the lists of two assistants: once, to what they saw, or never lost. */
@OptIn(ExperimentalCoroutinesApi::class)
class ListAnswersTest {
    private inner class Fleet(val scope: TestScope, val drafts: DraftStore = DraftStore(testDriver(), scope.backgroundScope)) {
        /** The open questions of each list. */
        val open = linkedMapOf("shop" to mutableListOf("Q1", "Q2"), "blog" to mutableListOf("Q1"))
        val rev = hashMapOf("shop" to 1L, "blog" to 1L)
        val posts = mutableListOf<Pair<String, JsonObject>>()
        val reads = mutableListOf<String>()

        /** Refuses what is sent: its status and words; 0 breaks the connection. */
        var refuses: Pair<Int, String>? = null

        /** So long the server takes for what is sent, and the list it can't write. */
        var takes = 0L
        var broken: String? = null

        /** The list nobody can read: by an error, or (with [cut]) without an answer. */
        var unread: String? = null
        var cut = false
        private val json = headersOf("Content-Type", "application/json")
        private val engine = testEngine(scope.testScheduler) { req ->
            val path = req.url.encodedPath.removePrefix("/fleet/v1/lists").trim('/')
            val parts = path.split('/')
            if (req.method == HttpMethod.Get) {
                reads += path
                if (path.isEmpty()) respond("""{"lists":[${rev.entries.joinToString(",") { """{"id":"${it.key}","rev":${it.value}}""" }}]}""", headers = json)
                else if (path == unread) if (cut) error("gone") else respond("""{"error":"no"}""", HttpStatusCode.InternalServerError, json)
                else respond(body(path), headers = json)
            } else {
                posts += path to FleetJson.parseToJsonElement(req.body.toByteArray().decodeToString()).jsonObject
                delay(takes)
                if (parts[0] == broken) return@testEngine respond("""{"error":"no"}""", HttpStatusCode.InternalServerError, json)
                refuses?.let { (status, why) -> if (status == 0) error("gone") else return@testEngine respond("""{"error":"$why"}""", HttpStatusCode.fromValue(status), json) }
                if (parts[1] == "questions") open.getValue(parts[0]) -= parts[2]
                rev[parts[0]] = rev.getValue(parts[0]) + 1
                respond("""{"rev":${rev[parts[0]]}}""", headers = json)
            }
        }

        private fun body(id: String) = """{"id":"$id","rev":${rev[id]},"about":{"title":"$id","running":"on"},"requests":{},"questions":{${
            open.getValue(id).joinToString(",") { """"$it":{"open":true,"text":"$id $it?","options":[{"label":"Yes"},{"label":"No"}],"for_good":${it == "Q2"},"at":5}""" }
        }}}"""

        private val api = FleetApi(engine, "https://fleet.example.lan:3470", "ptf_t")
        val state = MutableStateFlow(SessionsState(Snapshot(serverCapabilities = listOf(ServerCapability.LISTS)), Link.Live))
        val lists = Lists(state, scope.backgroundScope, { scope.testScheduler.currentTime }) { api }
        val answers = ListAnswers(state, lists, drafts, scope.backgroundScope, { scope.testScheduler.currentTime }) { api }

        fun list(id: String): OwnerList = lists.state.value.lists.first { it.id == id }
        fun q(id: String, n: String) = list(id).question(n)!!
        fun link(l: Link) {
            state.value = state.value.copy(link = l)
        }

        init {
            lists.watch(list = true)
            scope.runCurrent()
        }
    }

    @Test
    fun anAnswerGoesAfterAWhileAndCountsOnceTheListHasIt() = runTest {
        val f = Fleet(this)
        assertEquals(listOf("shop", "blog"), f.lists.state.value.lists.map { it.id }.sortedDescending())
        val q = f.q("shop", "Q1")
        assertTrue(f.answers.pick("shop", q, 2))
        advanceTimeBy(ListAnswers.HOLD_MS - 1)
        assertEquals(emptyList(), f.posts)
        assertEquals(GivenStep.Holding, f.answers.state.value.of("shop", "Q1")?.step)
        advanceTimeBy(2)
        runCurrent()
        val (path, body) = f.posts.single()
        assertEquals("shop/questions/Q1/answer", path)
        assertEquals(setOf("shown", "picked"), body.keys)
        assertEquals("2", body["picked"]?.jsonPrimitive?.content)
        assertEquals(q.shown, body["shown"])
        // The list was read again at once, and no longer asks.
        assertNull(f.answers.state.value.of("shop", "Q1"))
        assertEquals(listOf("Q2"), f.list("shop").questions.map { it.question.id })
        // The same number on another list is another question.
        assertEquals(listOf("Q1"), f.list("blog").questions.map { it.question.id })
    }

    /** Answered without a connection, and the question was taken back before it arrived. */
    @Test
    fun wordsForAQuestionThatIsGoneAreInTheAssistantsField() = runTest {
        val f = Fleet(this)
        f.link(Link.Reconnecting(null))
        f.answers.type("shop", "", "one more thing")
        f.answers.type("shop", "Q1", "only the brass one")
        assertTrue(f.answers.say("shop", f.q("shop", "Q1"), "only the brass one"))
        f.answers.sendNow()
        f.open.getValue("shop") -= "Q1"
        f.rev["shop"] = 2
        f.refuses = 400 to "Q1 was taken back"
        f.link(Link.Live)
        runCurrent()
        assertNull(f.answers.state.value.of("shop", "Q1"))
        assertEquals("one more thing\nonly the brass one", f.answers.typed("shop"))
        assertEquals("", f.answers.typed("shop", "Q1"))
    }

    @Test
    fun takenBackNothingGoes() = runTest {
        val f = Fleet(this)
        f.answers.type("blog", "Q1", "only on phones")
        assertTrue(f.answers.say("blog", f.q("blog", "Q1"), " only on phones "))
        assertEquals("Q1", f.answers.undo()?.question)
        advanceTimeBy(60_000)
        assertEquals(emptyList(), f.posts)
        assertEquals("only on phones", f.answers.typed("blog", "Q1"))
        assertNull(f.answers.undo())
        assertFalse(f.answers.say("blog", f.q("blog", "Q1"), "  "))
        assertFalse(f.answers.pick("blog", f.q("blog", "Q1"), 3))
    }

    @Test
    fun theNextAnswerSendsTheOneBeforeWhicheverListAsked() = runTest {
        val f = Fleet(this)
        f.answers.pick("shop", f.q("shop", "Q1"), 1)
        f.answers.say("blog", f.q("blog", "Q1"), "Tuesday")
        runCurrent()
        assertEquals(listOf("shop/questions/Q1/answer"), f.posts.map { it.first })
        advanceTimeBy(ListAnswers.HOLD_MS + 1)
        assertEquals(listOf("shop/questions/Q1/answer", "blog/questions/Q1/answer"), f.posts.map { it.first })
        assertEquals("Tuesday", f.posts[1].second["words"]?.jsonPrimitive?.content)
    }

    @Test
    fun whatCannotBeUndoneWaitsLonger() = runTest {
        val f = Fleet(this)
        f.answers.pick("shop", f.q("shop", "Q2"), 1)
        advanceTimeBy(ListAnswers.HOLD_FOR_GOOD_MS - 1)
        assertEquals(emptyList(), f.posts)
        advanceTimeBy(2)
        assertEquals(1, f.posts.size)
    }

    @Test
    fun withoutAConnectionItWaitsAlsoThroughAnEndOfTheApp() = runTest {
        val f = Fleet(this)
        f.link(Link.Reconnecting(null))
        f.answers.pick("shop", f.q("shop", "Q1"), 1)
        f.answers.tell("blog", "Write about the cart")
        advanceTimeBy(60_000)
        assertEquals(emptyList(), f.posts)
        assertEquals(GivenStep.Going, f.answers.state.value.of("shop", "Q1")?.step)
        val again = Fleet(this, f.drafts)
        advanceTimeBy(1_000)
        assertEquals(listOf("shop/questions/Q1/answer", "blog/messages"), again.posts.map { it.first })
        assertEquals(emptyList(), again.answers.state.value.given)
        assertEquals(emptyList(), again.answers.state.value.told)
    }

    @Test
    fun anAnswerThatLeftIsNotOvertaken() = runTest {
        val f = Fleet(this)
        f.takes = 10_000
        val q = f.q("shop", "Q1")
        assertTrue(f.answers.pick("shop", q, 1))
        // While it is held, another takes its place, with the time anew.
        advanceTimeBy(3_000)
        assertTrue(f.answers.pick("shop", q, 2))
        advanceTimeBy(3_000)
        assertEquals(emptyList(), f.posts)
        advanceTimeBy(2_001)
        assertFalse(f.answers.pick("shop", q, 1))
        advanceTimeBy(60_000)
        assertEquals(listOf("2"), f.posts.map { it.second["picked"]?.jsonPrimitive?.content })
    }

    @Test
    fun aListThatFailsHoldsUpNoOther() = runTest {
        val f = Fleet(this)
        f.broken = "shop"
        f.answers.tell("shop", "one")
        f.answers.tell("shop", "two")
        f.answers.tell("blog", "three")
        runCurrent()
        assertEquals(listOf("shop/messages", "blog/messages"), f.posts.map { it.first })
        // Mended: what waits goes with the next thing said, in its order.
        f.broken = null
        f.posts.clear()
        f.answers.tell("blog", "four")
        runCurrent()
        assertEquals(listOf("one", "two", "four"), f.posts.map { it.second["text"]?.jsonPrimitive?.content })
    }

    @Test
    fun whatMayBeOnItsWayIsNotTakenBack() = runTest {
        val f = Fleet(this)
        f.takes = 1_000
        f.answers.tell("blog", "Write about the cart")
        runCurrent()
        f.answers.untell(f.answers.state.value.told.single())
        assertEquals("", f.answers.typed("blog"))
        assertEquals(1, f.answers.state.value.told.size)
    }

    @Test
    fun aTryThatBreaksGoesAgainAsTheSame() = runTest {
        val f = Fleet(this)
        f.refuses = 0 to ""
        f.answers.tell("blog", "Write about the cart")
        advanceTimeBy(2_000)
        assertEquals(1, f.answers.state.value.told.size)
        f.refuses = null
        advanceTimeBy(20_000)
        assertEquals(emptyList(), f.answers.state.value.told)
        assertTrue(f.posts.size > 1)
        assertEquals(1, f.posts.map { it.second["send_id"] }.toSet().size)
        f.answers.tell("blog", "Write about the cart")
        runCurrent()
        assertNotEquals(f.posts[0].second["send_id"], f.posts.last().second["send_id"])
    }

    @Test
    fun aQuestionThatChangedWaitsAgainAndSaysSo() = runTest {
        val f = Fleet(this)
        f.refuses = 409 to "that isn't just what you were shown"
        f.answers.pick("shop", f.q("shop", "Q1"), 1)
        advanceTimeBy(ListAnswers.HOLD_MS + 1)
        runCurrent()
        val g = f.answers.state.value.of("shop", "Q1")!!
        assertEquals(GivenStep.Failed to ListAnswers.CHANGED, g.step to g.why)
        advanceTimeBy(60_000)
        assertEquals(1, f.posts.size)
        // Answered elsewhere meanwhile: nothing is left to say.
        f.open.getValue("shop") -= "Q1"
        f.rev["shop"] = 9
        advanceTimeBy(Lists.OFTEN_MS + 1)
        assertNull(f.answers.state.value.of("shop", "Q1"))
    }

    @Test
    fun wordsThatWereRefusedAreKept() = runTest {
        val f = Fleet(this)
        f.refuses = 400 to "too long"
        f.answers.type("blog", "", "Write about the cart")
        f.answers.tell("blog", "Write about the cart")
        runCurrent()
        assertEquals("", f.answers.typed("blog"))
        val told = f.answers.state.value.told.single()
        assertEquals("too long", told.why)
        f.answers.type("blog", "", "And the price")
        f.answers.untell(told)
        assertEquals("And the price\nWrite about the cart", f.answers.typed("blog"))
    }

    @Test
    fun aListIsReadAgainOnlyWhenSomethingChanged() = runTest {
        val f = Fleet(this)
        f.reads.clear()
        advanceTimeBy(Lists.OFTEN_MS + 1)
        assertEquals(listOf(""), f.reads)
        f.rev["blog"] = 2
        advanceTimeBy(Lists.OFTEN_MS)
        assertEquals(listOf("", "", "blog"), f.reads)
        f.lists.unwatch(list = true)
        f.reads.clear()
        advanceTimeBy(600_000)
        assertEquals(emptyList(), f.reads)
    }

    /** Where a request stands hangs on the sessions, and on the time. */
    @Test
    fun aListIsReadAgainForItsSessionsAndItsAge() = runTest {
        val f = Fleet(this)
        fun sessions(vararg s: FleetSession) {
            f.state.value = SessionsState(Snapshot(sessions = s.toList(), serverCapabilities = listOf(ServerCapability.LISTS)), Link.Live)
        }
        val a = FleetSession(sessionId = "a", state = SessionState.Working)
        sessions(a)
        advanceTimeBy(Lists.OFTEN_MS + 1)
        f.reads.clear()
        sessions(a.copy(activity = Activity(ActivityKind.Idle)))
        advanceTimeBy(Lists.OFTEN_MS)
        assertEquals(listOf("", "blog", "shop"), f.reads.sorted())
        f.reads.clear()
        advanceTimeBy(Lists.AGE_MS + Lists.OFTEN_MS)
        assertEquals(1, f.reads.count { it == "shop" })
    }

    @Test
    fun aListThatCantBeReadHoldsUpNoOther() = runTest {
        for (without in listOf(false, true)) {
            val f = Fleet(this)
            f.cut = without
            f.unread = "shop"
            f.rev["shop"] = 5
            f.answers.pick("blog", f.q("blog", "Q1"), 1)
            advanceTimeBy(ListAnswers.HOLD_MS + Lists.OFTEN_MS + 1)
            assertEquals(setOf("shop"), f.lists.state.value.old)
            assertEquals(2, f.list("shop").questions.size)
            assertEquals(0, f.list("blog").questions.size)
            assertEquals(OnLists(), f.answers.state.value)
        }
    }

    @Test
    fun aServerWithoutListsIsNotAsked() = runTest {
        val f = Fleet(this)
        f.state.value = SessionsState(Snapshot(), Link.Live)
        advanceTimeBy(Lists.OFTEN_MS + 1)
        f.reads.clear()
        advanceTimeBy(60_000)
        assertEquals(emptyList(), f.reads)
        assertEquals(emptyList(), f.lists.state.value.lists)
    }
}
