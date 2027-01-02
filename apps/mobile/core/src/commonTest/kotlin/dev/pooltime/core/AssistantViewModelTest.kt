package dev.pooltime.core

import dev.pooltime.core.board.BoardPictures
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.lists.ListAnswers
import dev.pooltime.core.lists.Lists
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.AlertsWith
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.ProfileInfo
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.FleetApiFactory
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.ProfileFilterStore
import dev.pooltime.core.repo.SessionsState
import dev.pooltime.core.sessions.ProfileFilter
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.MemoryFileCache
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.store.Preferences
import dev.pooltime.core.lists.Turn
import dev.pooltime.core.lists.Turns
import dev.pooltime.core.vm.AssistantViewModel
import dev.pooltime.core.vm.BoardViewModel
import io.ktor.client.engine.mock.respond
import io.ktor.http.HttpMethod
import io.ktor.http.headersOf
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import kotlinx.coroutines.test.advanceTimeBy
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

/** What all assistants ask, one after the other, and what becomes of it while the lists change. */
@OptIn(ExperimentalCoroutinesApi::class)
class AssistantViewModelTest {
    @BeforeTest
    fun main() = Dispatchers.setMain(UnconfinedTestDispatcher())

    @AfterTest
    fun reset() = Dispatchers.resetMain()

    private class Fleet(val scope: TestScope, val files: MemoryFileCache = MemoryFileCache(), link: Link = Link.Live) {
        /** The open questions of each list, as `Q1 at`, oldest first across both. */
        val open = linkedMapOf("shop" to linkedMapOf("Q1" to 10, "Q2" to 30), "blog" to linkedMapOf("Q1" to 20))
        val profile = hashMapOf("shop" to "a", "blog" to "a")
        var rev = 1L
        var label = "Yes"
        var running = hashMapOf("shop" to "on", "blog" to "on")
        var gate: CompletableDeferred<Unit>? = null
        private val json = headersOf("Content-Type", "application/json")
        private val engine = testEngine(scope.testScheduler) { req ->
            val path = req.url.encodedPath.removePrefix("/fleet/v1/lists").trim('/').split('/')
            if (req.method != HttpMethod.Get) {
                if (path.size == 1) {
                    running[path[0]] = "off"
                    rev++
                    gate?.await()
                    return@testEngine respond("""{"rev":$rev}""", headers = json)
                }
                if (path[1] == "questions") open.getValue(path[0]) -= path[2]
                return@testEngine respond("""{"rev":${++rev}}""", headers = json)
            }
            if (path[0].isEmpty()) respond("""{"lists":[${open.keys.joinToString(",") { """{"id":"$it","rev":$rev${if (running[it] == "off") "" else ""","sessions":[]"""}}""" }}]}""", headers = json)
            else respond(
                """{"id":"${path[0]}","profile":"${profile[path[0]]}","rev":$rev,"setup":{"state":"approved"},"about":{"title":"${path[0]}","running":"${running[path[0]]}","assistant":"${path[0]}-1"},"questions":{${
                    open.getValue(path[0]).entries.joinToString(",") { (q, at) -> """"$q":{"open":true,"text":"${path[0]} $q?","at":$at,"options":[{"label":"$label"},{"label":"No"}]}""" }
                }}}""",
                headers = json,
            )
        }
        private val api = FleetApi(engine, "https://fleet.example.lan:3470", "ptf_t")
        val state = MutableStateFlow(SessionsState(Snapshot(machines = listOf(MachineInfo(name = "box", profiles = listOf(ProfileInfo(id = "a"), ProfileInfo(id = "b")))), serverCapabilities = listOf(ServerCapability.LISTS)), link))
        private val now = { scope.testScheduler.currentTime }
        val lists = Lists(state, scope.backgroundScope, now, files) { api }
        val answers = ListAnswers(state, lists, DraftStore(testDriver(), scope.backgroundScope), scope.backgroundScope, now) { api }
        val filter = ProfileFilterStore(Preferences(MemoryStore()), MutableStateFlow(null))
        private val pictures = BoardPictures(ConnectionRepository(CredentialStore(MemoryStore()), FleetApiFactory { _, _, _ -> api }), scope.backgroundScope)
        val turns = Turns(lists, scope.backgroundScope) { api }
        var done = 0

        fun screen(first: String = "", answering: Boolean = first.isEmpty()) = AssistantViewModel(first, answering, state, lists, answers, pictures, filter, turns, dev.pooltime.core.needs.NeedAnswers(state, DraftStore(testDriver(), scope.backgroundScope), scope.backgroundScope, now) { api }, null, { api }, now).also { vm ->
            vm.shown()
            scope.backgroundScope.launch { vm.done.collect { done++ } }
            scope.runCurrent()
        }

        /** The lists change, and are read anew. */
        fun changes(how: () -> Unit) {
            how()
            rev++
            scope.advanceTimeBy(Lists.OFTEN_MS + 1)
            scope.runCurrent()
        }
    }

    private val AssistantViewModel.at get() = ui.value.board.current?.id
    private fun AssistantViewModel.option(n: Int) = ui.value.board.current!!.question!!.options[n - 1]

    private fun TestScope.settled() {
        advanceTimeBy(BoardViewModel.SETTLE_MS)
        runCurrent()
    }

    @Test
    fun theOldestFirstAcrossAllAndThenDone() = runTest {
        val f = Fleet(this)
        val vm = f.screen()
        assertEquals("shop/Q1", vm.at)
        assertEquals("shop", vm.ui.value.shown?.list?.id)
        settled()
        assertTrue(vm.pick(vm.option(1)))
        assertEquals("blog/Q1", vm.at)
        assertEquals("blog", vm.ui.value.shown?.list?.id)
        // It came there this very moment: the tap was meant for the one before.
        assertFalse(vm.pick(vm.option(1)))
        settled()
        assertTrue(vm.say("Tomorrow"))
        settled()
        assertEquals(0, f.done)
        assertTrue(vm.pick(vm.option(2)))
        runCurrent()
        assertEquals(1, f.done)
    }

    @Test
    fun takenBackItIsOpenAgainWithItsWords() = runTest {
        val f = Fleet(this)
        val vm = f.screen("blog-1")
        assertNull(vm.at)
        vm.select("blog/Q1")
        assertTrue(vm.say("Not before noon"))
        assertEquals("shop/Q2", vm.at)
        vm.undo()
        assertEquals("blog/Q1", vm.at)
        assertEquals("Not before noon", vm.words(vm.ui.value.board.current!!.question!!))
    }

    /** What they typed for a question that went is in the field for its assistant. */
    @Test
    fun aQuestionThatGoesLosesNoWords() = runTest {
        val f = Fleet(this)
        val vm = f.screen("shop-1")
        vm.select("shop/Q1")
        vm.type(vm.ui.value.board.current!!.question!!, "Only with the price on top")
        // What stood in the field already stays.
        vm.typeMessage("shop", "Add gift cards")
        f.changes { f.open.getValue("shop") -= "Q1" }
        assertEquals("No longer asked: shop Q1?. What you typed is in the field for shop.", vm.ui.value.board.notice)
        assertEquals("blog/Q1", vm.at)
        vm.select(null)
        assertEquals("Add gift cards\nOnly with the price on top", vm.message("shop"))
    }

    /** Its answers changed under their finger. */
    @Test
    fun whatJustChangedTakesNoTap() = runTest {
        val f = Fleet(this)
        val vm = f.screen()
        f.changes { f.label = "Delete it" }
        assertEquals("Delete it", vm.option(1).label)
        assertFalse(vm.pick(vm.option(1)))
        settled()
        assertTrue(vm.pick(vm.option(1)))
    }

    /** Turned off in a terminal, say: nothing of it is left to show. */
    @Test
    fun theScreenOfOneThatWasTurnedOffGoes() = runTest {
        val f = Fleet(this)
        val vm = f.screen("shop-1")
        f.changes { f.running["shop"] = "off" }
        assertEquals(1, f.done)
    }

    /** The list has it off before the server answers: the screen stays until then. */
    @Test
    fun turnedOffFromItsScreenItGoesWithTheAnswer() = runTest {
        val f = Fleet(this)
        val vm = f.screen("shop-1")
        f.gate = CompletableDeferred()
        assertTrue(vm.turn(vm.ui.value.turnBox!!.list, Turn.Off))
        f.changes {}
        assertEquals(0, f.done)
        assertEquals("shop", vm.ui.value.shown?.list?.id)
        assertEquals(Turn.Off, vm.ui.value.turnBox?.going)
        f.gate!!.complete(Unit)
        runCurrent()
        assertEquals(1, f.done)
    }

    @Test
    fun anotherProfilesAreLeftOut() = runTest {
        val f = Fleet(this)
        f.profile["blog"] = "b"
        f.filter.set(ProfileFilter.Only("a"))
        assertEquals(listOf("shop/Q1", "shop/Q2"), f.screen().ui.value.board.items.map { it.id })
        // But not the one that was opened.
        assertEquals("blog", f.screen("blog-1").ui.value.shown?.list?.id)
    }

    /** The app starts on the questions: until the sessions are there, nobody knows whether a profile is hidden. */
    @Test
    fun aHiddenProfilesQuestionIsNotOpenedFirst() = runTest {
        val files = MemoryFileCache()
        Fleet(this, files).run {
            profile["shop"] = "b"
            screen()
        }
        // The lists are known from before.
        val f = Fleet(this, files)
        f.profile["shop"] = "b"
        f.filter.set(ProfileFilter.Only("a"))
        val there = f.state.value
        f.state.value = SessionsState(link = Link.Reconnecting(null))
        val vm = f.screen()
        assertNull(vm.at)
        assertEquals(0, f.done)
        f.state.value = there
        runCurrent()
        assertEquals("blog/Q1", vm.at)
    }

    @Test
    fun whatWasSaidShowsUntilItIsThereAndAfter() = runTest {
        val f = Fleet(this)
        val vm = f.screen("shop-1")
        f.state.value = f.state.value.copy(link = Link.Reconnecting(null))
        vm.tell("shop", "Add gift cards", about = "R3")
        runCurrent()
        assertEquals(listOf("Add gift cards" to "R3"), vm.ui.value.told.map { it.text to it.about })
        f.state.value = f.state.value.copy(link = Link.Live)
        advanceTimeBy(1_000)
        assertEquals(emptyList(), vm.ui.value.told)
        assertEquals("Add gift cards", vm.ui.value.sent)
    }

    /** The profile that was picked is gone, and with one left nobody is asked which. */
    @Test
    fun aProfileThatIsGoneHidesNone() = runTest {
        val f = Fleet(this)
        f.filter.set(ProfileFilter.Only("gone"))
        assertEquals(3, f.screen().ui.value.board.items.size)
    }

    /** They write to the assistant, or are in its chat. */
    @Test
    fun nobodyIsMovedOnWhileTheyAreElsewhere() = runTest {
        val f = Fleet(this)
        f.open.getValue("shop") -= "Q2"
        f.open.getValue("blog").clear()
        val vm = f.screen()
        vm.stay(true)
        f.changes { f.open.getValue("shop") -= "Q1" }
        assertEquals("shop", vm.ui.value.shown?.list?.id)
        assertNull(vm.at)
        assertEquals(0, f.done)
        vm.stay(false)
        runCurrent()
        assertEquals(1, f.done)
    }

    /** One that a screen opens by itself takes no tap at once. */
    @Test
    fun whatOpensByItselfTakesNoTap() = runTest {
        val vm = Fleet(this).screen("shop-1")
        vm.select("shop/Q1", own = false)
        assertFalse(vm.pick(vm.option(1)))
        settled()
        assertTrue(vm.pick(vm.option(1)))
    }

    /** What the alert counts beside the list's questions: each of its sessions that waits, the longest first. */
    @Test
    fun whatItsSessionsWaitForIsThereToo() = runTest {
        val f = Fleet(this)
        fun session(id: String, since: Long, list: String = "shop", waits: Boolean = true) =
            FleetSession(machine = "box", sessionId = id, alertsWith = AlertsWith(list, "$list-1", waits, since))
        f.state.value = f.state.value.let { s ->
            s.copy(snapshot = s.snapshot!!.copy(sessions = listOf(session("late", 9), session("first", 3), session("shop-1", 1), session("works", 2, waits = false), session("other", 2, "blog"), FleetSession(machine = "box", sessionId = "own"))))
        }
        assertEquals(listOf("first", "late"), f.screen("shop-1").ui.value.others.map { it.sessionId })
        assertEquals(listOf("other"), f.screen("blog-1").ui.value.others.map { it.sessionId })
    }

    /** The app was ended, and starts where there is no connection. */
    @Test
    fun theLastListsAreThereWithoutAConnection() = runTest {
        val files = MemoryFileCache()
        Fleet(this, files).screen()
        val f = Fleet(this, files, Link.Reconnecting(null))
        val vm = f.screen("shop-1")
        assertEquals("shop", vm.ui.value.shown?.list?.title)
        assertEquals(3, vm.ui.value.board.items.size)
        assertTrue(vm.ui.value.offline && vm.ui.value.old != null)
        f.lists.clearAll()
        assertEquals(emptyList(), files.names())
    }
}
