package dev.pooltime.core

import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.lists.Lists
import dev.pooltime.core.lists.Says
import dev.pooltime.core.lists.SetUps
import dev.pooltime.core.lists.parseChecked
import dev.pooltime.core.lists.settingUp
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.ServerCapability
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
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlin.test.AfterTest
import kotlin.test.BeforeTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** What an owner does to an assistant that is being set up, and what becomes of it. */
@OptIn(ExperimentalCoroutinesApi::class)
class SetUpsTest {
    @BeforeTest
    fun main() = Dispatchers.setMain(UnconfinedTestDispatcher())

    @AfterTest
    fun reset() = Dispatchers.resetMain()

    private class Fleet(val scope: TestScope) {
        val texts = linkedMapOf<String, String>()
        val sent = mutableListOf<Pair<String, JsonObject>>()

        /** What the next call gets. */
        var answer: Pair<HttpStatusCode, String>? = HttpStatusCode.OK to """{"rev":1}"""
        var gate: CompletableDeferred<Unit>? = null

        /** The list that can't be read. */
        var broken: String? = null
        private val json = headersOf("Content-Type", "application/json")
        private val engine = testEngine(scope.testScheduler) { req ->
            val path = req.url.encodedPath.removePrefix("/fleet/v1")
            if (req.method != HttpMethod.Get) {
                sent += path to FleetJson.parseToJsonElement((req.body as TextContent).text).jsonObject
                gate?.await()
                val (status, text) = answer ?: error("no answer")
                return@testEngine respond(text, status, json)
            }
            if (path == "/lists") respond(texts.entries.joinToString(",", """{"lists":[""", "]}") { (id, t) -> """{"id":"$id","rev":${Regex("\"rev\":(\\d+)").find(t)!!.groupValues[1]}}""" }, headers = json)
            else if (broken != null && path.endsWith("/$broken")) respond("""{"error":"no"}""", HttpStatusCode.InternalServerError, json)
            else respond(texts.getValue(path.substringAfterLast('/')), headers = json)
        }
        private val api = FleetApi(engine, "https://fleet.example.lan:3470", "ptf_t")
        val state = MutableStateFlow(SessionsState(Snapshot(serverCapabilities = listOf(ServerCapability.LISTS)), Link.Live))
        private val now = { scope.testScheduler.currentTime }
        val lists = Lists(state, scope.backgroundScope, now) { api }.also { it.watch(list = true) }
        private val driver = testDriver()
        fun made() = SetUps(lists, DraftStore(driver, scope.backgroundScope), scope.backgroundScope, now) { api }
        val ups = made()
        val up get() = settingUp(lists.state.value.lists, null).single()
        val page get() = up.setUp.page!!

        fun has(text: String, id: String = "shop") {
            texts[id] = text
            lists.reload()
            scope.runCurrent()
        }
    }

    private val checked = parseChecked("""{"profile":"a","machine":"mini","says":"online","has":true,"missing":[{"what":"plugin","stops":false,"says":"Adds it."}],"prepare":{"plugin":true}}""")
    private val reading = """{"state":"reading"}"""

    /** The yes is to the page as it came, with the levels changed in the words they were shown with. */
    @Test
    fun aYesIsToWhatWasOnTheScreen() = runTest {
        val f = Fleet(this)
        f.has(SetUpLists.text(SetUpLists.ready()))
        val pick = f.page.picks[0]
        assertFalse(f.ups.approve("shop", f.page), "the levels were not on the screen")
        f.ups.reads("shop", f.page)
        f.ups.saw("shop", f.page)
        f.ups.set("shop", pick, pick.area.offered[2])
        assertEquals("all" to true, f.ups.state.value.level("shop", pick).let { it.first.id to it.second })
        assertTrue(f.ups.approve("shop", f.page))
        runCurrent()
        val (path, body) = f.sent.single()
        assertEquals("/lists/shop/setup/approve", path)
        assertEquals(FleetJson.parseToJsonElement(SetUpLists.page()), body["shown"])
        assertEquals("""[{"area":"merge","level":"all","does":"It does all."}]""", body["levels"]!!.jsonArray.toString())
        // Once the list shows it, nothing of it is left here.
        f.has(SetUpLists.text("""{"state":"approved"}""", rev = 2, running = "on"))
        assertEquals(emptyMap(), f.ups.state.value.pages)
        assertEquals(emptyMap(), f.ups.state.value.saying)
    }

    @Test
    fun anotherPageHasToBeReadAnew() = runTest {
        val f = Fleet(this)
        f.has(SetUpLists.text(SetUpLists.ready()))
        f.ups.saw("shop", f.page)
        f.has(SetUpLists.text(SetUpLists.ready(SetUpLists.page().replace("Coupon", "Basket")), rev = 2))
        assertFalse(f.ups.approve("shop", f.page))
        f.ups.saw("shop", f.page)
        f.answer = HttpStatusCode.Conflict to """{"error":"it is another"}"""
        assertTrue(f.ups.approve("shop", f.page))
        runCurrent()
        assertEquals("Not approved: the page changed meanwhile. Look at it again.", f.ups.state.value.refused["shop"])
    }

    /** A level that was proposed again is no change, and one whose words are others by now doesn't count. */
    @Test
    fun whatTheyChangedStaysAsTheyWereShownIt() = runTest {
        val f = Fleet(this)
        f.has(SetUpLists.text(SetUpLists.ready()))
        val pick = f.page.picks[0]
        f.ups.set("shop", pick, pick.area.offered[0])
        f.ups.type("shop", "We release on")
        advanceTimeBy(1_000)
        runCurrent()
        assertEquals(f.ups.state.value.pages, f.made().state.value.pages, "after an end of the app")
        f.has(SetUpLists.text(SetUpLists.ready(), rev = 2).replace("It does ask.", "It asks first."))
        assertEquals("some" to false, f.ups.state.value.level("shop", f.page.picks[0]).let { it.first.id to it.second })
        f.ups.set("shop", pick, pick.level)
        assertEquals(emptyMap(), f.ups.state.value.pages.getValue("shop").levels)
    }

    /** Sent twice, as its answer was lost, it is said once. */
    @Test
    fun whatIsWrongGoesUnderOneId() = runTest {
        val f = Fleet(this)
        f.has(SetUpLists.text(SetUpLists.ready()))
        assertFalse(f.ups.wrong("shop"))
        f.ups.type("shop", " We release on Fridays ")
        f.answer = null
        assertTrue(f.ups.wrong("shop"))
        runCurrent()
        assertEquals("Not confirmed: the fleet server doesn't answer. Try again.", f.ups.state.value.refused["shop"])
        assertEquals(" We release on Fridays ", f.ups.state.value.pages.getValue("shop").wrong)
        f.answer = HttpStatusCode.OK to """{"rev":2}"""
        f.ups.wrong("shop")
        runCurrent()
        assertEquals(1, f.sent.map { it.second["send_id"] }.toSet().size)
        assertEquals("We release on Fridays", f.sent[0].second["text"]!!.jsonPrimitive.content)
        assertEquals(Says.Wrong, f.ups.state.value.saying["shop"], "until the list has it")
        f.has(SetUpLists.text(reading, rev = 2, messages = """{"M1":{"text":"We release on Fridays","of_page":true}}"""))
        assertEquals("We release on Fridays", f.up.setUp.said)
        assertEquals(emptyMap(), f.ups.state.value.saying + f.ups.state.value.pages)
        f.has(SetUpLists.text(SetUpLists.ready(), rev = 3))
        f.ups.type("shop", "And on Mondays")
        f.ups.wrong("shop")
        runCurrent()
        assertNotEquals(f.sent[0].second["send_id"], f.sent[2].second["send_id"])
    }

    @Test
    fun aStartGoesAsItWasShownAndIsOverWhenTheListHasIt() = runTest {
        val f = Fleet(this)
        f.gate = CompletableDeferred()
        f.answer = HttpStatusCode.OK to """{"id":"shop","machine":"mini","session":"shop-1"}"""
        assertTrue(f.ups.begin("example/shop", checked, keep = null))
        assertFalse(f.ups.begin("example/shop", checked, keep = null), "one at a time")
        runCurrent()
        val (path, body) = f.sent.single()
        assertEquals("/assistants" to """{"profile":"a","project":"example/shop","machine":"mini","prepare":{"plugin":true}}""", path to body.toString())
        // The list is there before its session is.
        f.has(SetUpLists.text(reading, assistant = null))
        assertEquals(setOf("example/shop"), f.ups.state.value.begun.keys)
        f.gate!!.complete(Unit)
        f.has(SetUpLists.text(reading, rev = 2))
        assertEquals(emptyMap(), f.ups.state.value.begun)
    }

    @Test
    fun whyItDidNotStartIsSaid() = runTest {
        val f = Fleet(this)
        f.answer = HttpStatusCode.BadGateway to """{"error":"the session did not start on mini: no room"}"""
        f.ups.begin("example/shop", checked, keep = true)
        runCurrent()
        assertEquals("the session did not start on mini: no room", f.ups.state.value.failed["example/shop"]?.why)
        // Nobody knows: the lists tell, or after a while that they don't.
        f.answer = null
        f.ups.begin("example/shop", checked, keep = true)
        runCurrent()
        assertNull(f.ups.state.value.failed["example/shop"])
        advanceTimeBy(SetUps.LOST_MS + 2 * Lists.OFTEN_MS)
        runCurrent()
        assertEquals("the fleet server didn't say whether it did" to true, f.ups.state.value.failed.getValue("example/shop").let { it.why to it.unsure })
        // It did after all.
        f.has(SetUpLists.text(reading))
        assertEquals(emptyMap(), f.ups.state.value.failed)
        f.texts.clear()
        f.lists.reload()
        runCurrent()
        f.ups.begin("example/shop", checked, keep = true)
        runCurrent()
        f.has(SetUpLists.text(reading))
        assertEquals(emptyMap(), f.ups.state.value.begun + f.ups.state.value.failed)
    }

    /** Neither a proxy's words nor a machine that didn't answer in time say that it didn't start. */
    @Test
    fun aStartThatMayGoOnIsNotOver() = runTest {
        for (said in listOf(HttpStatusCode(524, "") to "error code: 524", HttpStatusCode.GatewayTimeout to """{"error":"machine mini did not answer in time"}""")) {
            val f = Fleet(this)
            f.answer = said
            f.ups.begin("example/shop", checked, keep = null)
            runCurrent()
            assertEquals(setOf("example/shop") to emptyMap(), f.ups.state.value.run { begun.keys to failed })
        }
    }

    /** While this phone has no connection nobody looked: nothing is known to have failed. */
    @Test
    fun withoutAConnectionNoStartIsOver() = runTest {
        val f = Fleet(this)
        f.answer = null
        f.ups.begin("example/shop", checked, keep = null)
        runCurrent()
        f.state.value = f.state.value.copy(link = Link.Idle)
        advanceTimeBy(2 * SetUps.LOST_MS)
        assertEquals(setOf("example/shop") to emptyMap(), f.ups.state.value.run { begun.keys to failed })
    }

    /** A yes is to the page they know that they read, also where another one fits the same screen. */
    @Test
    fun aPageThatChangedIsReadAnewFirst() = runTest {
        val f = Fleet(this)
        f.has(SetUpLists.text(SetUpLists.ready()))
        f.ups.reads("shop", f.page)
        f.ups.saw("shop", f.page)
        f.has(SetUpLists.text(SetUpLists.ready(SetUpLists.page().replace("your last 5", "your last 6")), rev = 2))
        assertTrue(f.ups.state.value.changed("shop", f.page))
        f.ups.saw("shop", f.page)
        assertFalse(f.ups.approve("shop", f.page))
        f.ups.reads("shop", f.page)
        assertFalse(f.ups.approve("shop", f.page))
        f.ups.saw("shop", f.page)
        assertTrue(f.ups.approve("shop", f.page))
    }

    /** The answer got lost, the words didn't: the list has them. */
    @Test
    fun wordsThatTheListHasAreThere() = runTest {
        val f = Fleet(this)
        f.has(SetUpLists.text(SetUpLists.ready()))
        f.ups.type("shop", "On Fridays")
        f.answer = null
        f.ups.wrong("shop")
        runCurrent()
        assertTrue("shop" in f.ups.state.value.refused)
        f.has(SetUpLists.text(reading, rev = 2, messages = """{"M1":{"text":"On Fridays","at":1,"of_page":true}}"""))
        assertEquals(Triple(emptyMap(), emptyMap(), setOf("shop")), f.ups.state.value.run { Triple(pages, refused, corrects) })
    }

    /** The assistant corrected the page before this phone read the list again: nothing says any more what they wrote, but for its id. */
    @Test
    fun wordsThatWereHeededAlreadyAreThereToo() = runTest {
        val f = Fleet(this)
        f.has(SetUpLists.text(SetUpLists.ready()))
        f.ups.type("shop", "On Fridays")
        f.answer = null
        f.ups.wrong("shop")
        runCurrent()
        val id = f.sent.single().second["send_id"]!!.jsonPrimitive.content
        f.has(SetUpLists.text(SetUpLists.ready(), rev = 2, messages = """{"M1":{"text":"On Mondays","at":1,"of_page":true,"sorted_at":2,"key":"view:phone:other"}}"""))
        assertEquals("On Fridays", f.ups.state.value.pages["shop"]?.wrong, "others were")
        f.has(SetUpLists.text(SetUpLists.ready(), rev = 3, messages = """{"M1":{"text":"On Fridays","at":1,"of_page":true,"sorted_at":2,"key":"view:phone:$id"}}"""))
        assertEquals(emptyMap(), f.ups.state.value.run { pages + refused })
    }

    /** A list that nobody can read left every other start at "Starting" for good. */
    @Test
    fun aListThatCannotBeReadHoldsUpNoOtherStart() = runTest {
        val f = Fleet(this)
        f.has(SetUpLists.text(reading, id = "blog"), id = "blog")
        f.broken = "blog"
        f.texts["blog"] = f.texts.getValue("blog").replace("\"rev\":1", "\"rev\":2")
        f.answer = null
        f.ups.begin("example/shop", checked, keep = null)
        runCurrent()
        advanceTimeBy(SetUps.LOST_MS + 2 * Lists.OFTEN_MS)
        runCurrent()
        assertEquals(setOf("blog"), f.lists.state.value.old)
        assertTrue(f.ups.state.value.failed.getValue("example/shop").unsure)
    }

    @Test
    fun theFirstPageAfterAnotherStartIsNoChangedOne() = runTest {
        val f = Fleet(this)
        f.has(SetUpLists.text(SetUpLists.ready()))
        f.ups.reads("shop", f.page)
        f.has(SetUpLists.text("""{"state":"failed","why":"its session is gone"}""", rev = 2))
        f.answer = HttpStatusCode.OK to """{"id":"shop","machine":"mini","session":"shop-2"}"""
        assertTrue(f.ups.again(f.up))
        runCurrent()
        f.has(SetUpLists.text(SetUpLists.ready(SetUpLists.page().replace("Coupon", "Basket")), rev = 3, assistant = "shop-2"))
        assertFalse(f.ups.state.value.changed("shop", f.page))
    }

    /** The one that failed is on the list until the new one is. */
    @Test
    fun oneThatFailedIsStartedAgain() = runTest {
        val f = Fleet(this)
        f.has(SetUpLists.text("""{"state":"failed","why":"its session is gone"}"""))
        f.answer = HttpStatusCode.OK to """{"id":"shop","machine":"mini","session":"shop-2"}"""
        assertTrue(f.ups.again(f.up))
        runCurrent()
        assertEquals("""{"profile":"a","project":"example/shop","again":true}""", f.sent.single().second.toString())
        assertEquals(setOf("example/shop"), f.ups.state.value.begun.keys)
        f.has(SetUpLists.text(reading, rev = 2, assistant = "shop-2"))
        assertEquals(emptyMap(), f.ups.state.value.begun)
    }

    @Test
    fun stoppingStopsNoneThatWorks() = runTest {
        val f = Fleet(this)
        f.has(SetUpLists.text(reading))
        f.ups.stop("shop")
        runCurrent()
        assertEquals("/lists/shop" to """{"running":"off","unapproved":true}""", f.sent.single().let { it.first to it.second.toString() })
    }
}
