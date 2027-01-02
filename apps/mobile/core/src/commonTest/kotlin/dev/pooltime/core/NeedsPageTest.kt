package dev.pooltime.core

import dev.pooltime.core.board.standLine
import dev.pooltime.core.board.BoardPictures
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.lists.ListAnswers
import dev.pooltime.core.lists.Lists
import dev.pooltime.core.lists.Turns
import dev.pooltime.core.needs.NeedAnswers
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.Activity
import dev.pooltime.core.proto.ActivityKind
import dev.pooltime.core.proto.AlertsWith
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.FleetApiFactory
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.ProfileFilterStore
import dev.pooltime.core.repo.SessionsState
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.MemoryFileCache
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.store.Preferences
import dev.pooltime.core.vm.AssistantViewModel
import dev.pooltime.core.vm.BoardViewModel
import dev.pooltime.core.vm.Stand
import io.ktor.client.engine.mock.respond
import io.ktor.http.HttpMethod
import io.ktor.http.headersOf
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
import kotlin.test.AfterTest
import kotlin.test.BeforeTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/** What the sessions an assistant looks after wait with, on its page beside its own questions. */
@OptIn(ExperimentalCoroutinesApi::class)
class NeedsPageTest {
    @BeforeTest
    fun main() = Dispatchers.setMain(UnconfinedTestDispatcher())

    @AfterTest
    fun reset() = Dispatchers.resetMain()

    private val caps = listOf(Capability.PEEK_WROTE, Capability.REPLY_ONCE, Capability.REPLY_AFTER)

    private class Fleet(val scope: TestScope, caps: List<String>) {
        var asks = "Which card?"
        var message = "m1"
        val replies = mutableListOf<String>()
        private val json = headersOf("Content-Type", "application/json")
        private val engine = testEngine(scope.testScheduler) { req ->
            val path = req.url.encodedPath.removePrefix("/fleet/v1/")
            when {
                path.endsWith("/peek") -> respond(
                    """{"result":{"ok":true,"peek":{"last":{"id":"$message","text":"$asks"},"wrote":{"asks":"$asks","line":"$asks","choices":["red","blue"],"rest":"Both drawn."}}}}""", headers = json,
                )
                req.method != HttpMethod.Get -> {
                    replies += path
                    respond("""{"result":{"ok":true}}""", headers = json)
                }
                path == "lists" -> respond("""{"lists":[{"id":"shop","rev":1}]}""", headers = json)
                else -> respond("""{"id":"shop","profile":"a","rev":1,"about":{"title":"shop","running":"on","assistant":"shop-1"},"questions":{}}""", headers = json)
            }
        }
        private val api = FleetApi(engine, "https://fleet.example.lan:3470", "ptf_t")
        private val card = FleetSession(
            machine = "mini", sessionId = "cards", jobId = "j1", name = "cart cards", state = SessionState.Blocked, status = SessionStatus.Idle,
            activity = Activity(ActivityKind.Active), needs = "Which card?", profile = "a", alertsWith = AlertsWith("shop", "shop-1", true, 5),
        )
        val state = MutableStateFlow(
            SessionsState(Snapshot(machines = listOf(MachineInfo(name = "mini", online = true, capabilities = caps)), sessions = listOf(card), serverCapabilities = caps + ServerCapability.LISTS), Link.Live),
        )
        private val now = { scope.testScheduler.currentTime }
        private val lists = Lists(state, scope.backgroundScope, now, MemoryFileCache()) { api }
        private val drafts = DraftStore(testDriver(), scope.backgroundScope)
        private val answers = ListAnswers(state, lists, drafts, scope.backgroundScope, now) { api }
        val needs = NeedAnswers(state, drafts, scope.backgroundScope, now, { a -> if (a.words != null && answers.typed(a.list, a.item).trim() == a.words) answers.type(a.list, a.item, "") }) { api }
        private val pictures = BoardPictures(ConnectionRepository(CredentialStore(MemoryStore()), FleetApiFactory { _, _, _ -> api }), scope.backgroundScope)

        fun typed(item: String) = answers.typed("shop", item)

        fun screen() = AssistantViewModel(
            "shop-1", false, state, lists, answers, pictures, ProfileFilterStore(Preferences(MemoryStore()), MutableStateFlow(null)), Turns(lists, scope.backgroundScope) { api },
            needs, dev.pooltime.core.prompt.Prompts(state, { api }, drafts, scope.backgroundScope), { api }, now,
        ).also {
            it.shown()
            scope.runCurrent()
        }

        fun session(f: (FleetSession) -> FleetSession) {
            val snap = state.value.snapshot!!
            state.value = state.value.copy(snapshot = snap.copy(sessions = snap.sessions.map(f)))
        }
    }

    private fun TestScope.settled() {
        advanceTimeBy(BoardViewModel.SETTLE_MS)
        runCurrent()
    }

    private val id = "shop/@cards:text:5"

    @Test
    fun aWaitingSessionOpensAsAQuestionWithItsChoices() = runTest {
        val f = Fleet(this, caps)
        val vm = f.screen()
        assertEquals(mapOf("cards" to id), vm.ui.value.opens)
        assertEquals(listOf(id), vm.ui.value.board.items.map { it.id })
        // It has its one row among the waiting sessions, not a second one among the assistant's questions.
        assertTrue(vm.ui.value.own.isEmpty())
        assertTrue(f.replies.isEmpty())
        vm.select(id)
        runCurrent()
        val item = vm.ui.value.board.current!!
        assertEquals("Which card?", item.question!!.text)
        assertEquals(listOf("red", "blue"), item.question!!.options.map { it.label })
        assertEquals("Both drawn.", item.need?.read?.wrote)
        assertEquals("cart cards", item.asker)
        // Its pictures lie on its machine, not on the assistant's.
        assertEquals("cards", vm.madeBy(item.question!!, "/home/user/shop/card.png")?.sessionId)
    }

    @Test
    fun aPickGoesToItsSessionAndTheRowIsGoneMeanwhile() = runTest {
        val f = Fleet(this, caps)
        val vm = f.screen()
        vm.select(id)
        settled()
        assertTrue(vm.pick(vm.ui.value.board.current!!.question!!.options[1]))
        assertTrue(vm.ui.value.opens.isEmpty() && vm.ui.value.others.isEmpty())
        // The bar names the session it goes to, not the assistant whose page this is.
        val held = vm.ui.value.board.holding!!
        assertTrue(standLine(held, "shop", 0).orEmpty().contains("goes to cart cards in"), standLine(held, "shop", 0))
        advanceTimeBy(NeedAnswers.HOLD_MS + 1)
        runCurrent()
        assertEquals(listOf("sessions/cards/reply"), f.replies)
    }

    @Test
    fun takenBackItIsOpenAgain() = runTest {
        val f = Fleet(this, caps)
        val vm = f.screen()
        vm.select(id)
        settled()
        assertTrue(vm.say("the red one"))
        vm.undo()
        assertEquals(id, vm.ui.value.board.current?.id)
        assertEquals("the red one", vm.words(vm.ui.value.board.current!!.question!!))
        assertEquals(Stand.Asks, vm.ui.value.board.current?.stand)
    }

    @Test
    fun anOlderMachineKeepsTodaysLink() = runTest {
        val f = Fleet(this, caps - Capability.PEEK_WROTE)
        val vm = f.screen()
        assertTrue(vm.ui.value.opens.isEmpty())
        assertTrue(vm.ui.value.board.items.isEmpty())
        assertEquals(listOf("cards"), vm.ui.value.others.map { it.sessionId })
    }

    /** Refused once the session went on: there is no question left to stand under, so the page says it. */
    @Test
    fun aRefusedAnswerToWhatIsGoneIsSaid() = runTest {
        val f = Fleet(this, caps - Capability.REPLY_AFTER)
        val vm = f.screen()
        vm.select(id)
        settled()
        assertTrue(vm.say("the red one"))
        f.message = "m2"
        advanceTimeBy(NeedAnswers.HOLD_MS + 1)
        runCurrent()
        f.session { it.copy(needs = null, state = SessionState.Working, alertsWith = null) }
        runCurrent()
        assertTrue(vm.ui.value.board.notice.orEmpty().startsWith("Not sent: “the red one” to cart cards"), vm.ui.value.board.notice)
        assertTrue(f.needs.state.value.isEmpty() && f.replies.isEmpty())
        assertEquals("the red one", vm.message("shop"))
    }

    /** The words went: they don't wait in the field to go a second time, also with the page gone. */
    @Test
    fun deliveredWordsLeaveTheField() = runTest {
        val f = Fleet(this, caps)
        val vm = f.screen()
        vm.select(id)
        settled()
        assertTrue(vm.say("the red one"))
        assertEquals("the red one", f.typed("@cards:text:5"))
        advanceTimeBy(NeedAnswers.HOLD_MS + 1)
        runCurrent()
        assertEquals("", f.typed("@cards:text:5"))
    }

    /** The session asks something newer in the same wait: the refusal of the old answer is not the new one's. */
    @Test
    fun aRefusalDoesNotStandUnderTheNextQuestion() = runTest {
        val f = Fleet(this, caps - Capability.REPLY_AFTER)
        val vm = f.screen()
        vm.select(id)
        settled()
        assertTrue(vm.say("the red one"))
        f.message = "m2"
        f.asks = "Delete the cart?"
        advanceTimeBy(NeedAnswers.HOLD_MS + 1)
        runCurrent()
        vm.select(id)
        runCurrent()
        val item = vm.ui.value.board.current!!
        assertEquals("Delete the cart?", item.question!!.text)
        assertTrue(item.answer == null && f.needs.state.value.isEmpty())
        assertEquals("" to "the red one", vm.words(item.question!!) to vm.message("shop"))
        assertTrue(vm.ui.value.board.notice.orEmpty().startsWith("Not sent"))
    }

    /** Another question under their finger takes no tap, and no answer that was meant for the one before. */
    @Test
    fun anotherQuestionOfTheSessionIsNotAnsweredByATapForTheOneBefore() = runTest {
        val f = Fleet(this, caps)
        val vm = f.screen()
        vm.select(id)
        settled()
        val red = vm.ui.value.board.current!!.question!!.options[0]
        vm.type(vm.ui.value.board.current!!.question!!, "not this")
        f.message = "m2"
        f.asks = "Delete the cart?"
        f.session { it.copy(needs = "Delete the cart?", alertsWith = it.alertsWith!!.copy(since = 9)) }
        runCurrent()
        assertFalse(vm.pick(red))
        // The new one comes up in its place, with nothing of the old in it.
        assertEquals("shop/@cards:text:9", vm.ui.value.board.current?.id)
        assertEquals("", vm.words(vm.ui.value.board.current!!.question!!))
        assertEquals("not this", vm.message("shop"))
        advanceTimeBy(NeedAnswers.HOLD_MS + 1)
        runCurrent()
        assertTrue(f.replies.isEmpty())
    }

    @Test
    fun readAnewItTakesNoTapForAMoment() = runTest {
        val f = Fleet(this, caps)
        val vm = f.screen()
        vm.select(id)
        settled()
        val red = vm.ui.value.board.current!!.question!!.options[0]
        f.asks = "Which colour?"
        f.message = "m2"
        f.session { it.copy(needs = "Which colour?") }
        runCurrent()
        assertEquals("Which colour?", vm.ui.value.board.current?.question?.text)
        assertFalse(vm.pick(red))
    }
}
