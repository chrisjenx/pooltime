package dev.pooltime.core

import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.drafts.PlanDraft
import dev.pooltime.core.drafts.QuestionDraft
import dev.pooltime.core.drafts.planDraft
import dev.pooltime.core.drafts.questionDraft
import dev.pooltime.core.drafts.questionDraftStale
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.transcript.Picks
import dev.pooltime.core.transcript.Question
import dev.pooltime.core.transcript.QuestionOption
import dev.pooltime.core.vm.SessionDetailViewModel
import io.ktor.client.engine.mock.respond
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpStatusCode
import io.ktor.http.content.TextContent
import io.ktor.http.headersOf
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/**
 * What is picked on a question card is kept per session and question, outside the session screen:
 * switching to another session (whose screen and ViewModel go) and back, or the app being killed,
 * finds the picks again, until the answer is sent or the question is no longer the open one.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class QuestionDraftTest {
    private val creds = Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")

    @AfterTest
    fun tearDown() = Dispatchers.resetMain()

    private val store = Question("Which store?", "Store", multiSelect = false, options = listOf(QuestionOption("SQLite", null, false), QuestionOption("Files", null, false)))
    private val platforms = Question("Which platforms?", "Platforms", multiSelect = true, options = listOf(QuestionOption("Android", null, false), QuestionOption("iOS", null, false)))

    private class Fleet(val repo: SessionsRepository, val conn: ConnectionRepository, val drafts: DraftStore)

    /** What the server heard of answers that were begun. */
    private val begun = mutableListOf<String>()
    private var refuses = 0

    private fun TestScope.fleet(scope: CoroutineScope = backgroundScope): Fleet {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val engine = testEngine(testScheduler) { req ->
            if (req.url.encodedPath.endsWith("/dialogs/begun")) {
                begun += (req.body as TextContent).text
                if (refuses-- > 0) return@testEngine respond("{}", HttpStatusCode.ServiceUnavailable)
            }
            respond("""{"machine":"mini-1","result":{"ok":true}}""", HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "application/json"))
        }
        val creds = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(creds) { s, _, t -> FleetApi(engine, s, t) }
        return Fleet(SessionsRepository(conn, scope), conn, DraftStore(testDriver(), scope))
    }

    @Test
    fun picksComeBackAfterSwitchingSessions() = runTest {
        val f = fleet()
        val picks = Picks().toggle(store, 0, "Files").typeOther(platforms, 1, "Desktop,\twith a tab\nand a line")
        val first = SessionDetailViewModel("s1", f.repo, f.conn, f.drafts, compute = StandardTestDispatcher(testScheduler))
        first.saveQuestion("toolu_1", picks, page = 1)
        advanceUntilIdle()
        // The user opens another session (the first screen and its ViewModel go)…
        val other = SessionDetailViewModel("s2", f.repo, f.conn, f.drafts, compute = StandardTestDispatcher(testScheduler))
        assertNull(other.questionDraft("toolu_1"), "another session's picks are its own")
        // …and back: a new ViewModel for the same session finds the picks and the question shown.
        val again = SessionDetailViewModel("s1", f.repo, f.conn, f.drafts, compute = StandardTestDispatcher(testScheduler))
        assertEquals(QuestionDraft("toolu_1", picks, page = 1), again.questionDraft("toolu_1"))
        // A different question in the same session starts empty.
        assertNull(again.questionDraft("toolu_2"))
    }

    /** So that no assistant closes the question under them: which one it is, and nothing of the picks. */
    @Test
    fun theServerHearsOnceThatAnAnswerWasBegun() = runTest {
        refuses = 1
        val f = fleet()
        val vm = SessionDetailViewModel("s1", f.repo, f.conn, f.drafts, compute = StandardTestDispatcher(testScheduler))
        vm.saveQuestion("toolu_1", Picks(), page = 1)
        runCurrent()
        assertEquals(emptyList(), begun, "only looked at")
        vm.saveQuestion("toolu_1", Picks().toggle(store, 0, "Files"), page = 0)
        vm.saveQuestion("toolu_1", Picks().toggle(store, 0, "SQLite"), page = 0)
        advanceTimeBy(10_000)
        val one = """{"session":"s1","dialog":"toolu_1"}"""
        assertEquals(listOf(one, one), begun, "again after a try that failed, and then no more")
    }

    @Test
    fun picksSurviveTheProcessGoing() = runTest {
        val f = fleet()
        val picks = Picks().toggle(store, 0, "SQLite")
        SessionDetailViewModel("s1", f.repo, f.conn, f.drafts, compute = StandardTestDispatcher(testScheduler)).saveQuestion("toolu_1", picks, page = 0)
        // Not waiting for the debounce: the ViewModel going flushes it.
        f.drafts.flush()
        assertEquals(picks, f.drafts.questionDraft("s1")?.picks)
    }

    /** And so does what is written about a plan. */
    @Test
    fun wordsAboutAPlanComeBackToo() = runTest {
        val f = fleet()
        val words = PlanDraft("toolu_1", "Not the lamp,\n\"please\"", open = true)
        SessionDetailViewModel("s1", f.repo, f.conn, f.drafts, compute = StandardTestDispatcher(testScheduler)).savePlan(words)
        f.drafts.flush()
        assertEquals(words, f.drafts.planDraft("s1"))
        assertNull(SessionDetailViewModel("s2", f.repo, f.conn, f.drafts, compute = StandardTestDispatcher(testScheduler)).planDraft("toolu_1"))
        val again = SessionDetailViewModel("s1", f.repo, f.conn, f.drafts, compute = StandardTestDispatcher(testScheduler))
        assertEquals(words, again.planDraft("toolu_1"))
        again.savePlan(PlanDraft("toolu_1"))
        assertNull(f.drafts.planDraft("s1"), "nothing written keeps nothing")
    }

    @Test
    fun thePicksStayWhileTheirAnswerIsOnItsWay() = runTest {
        val f = fleet()
        val vm = SessionDetailViewModel("s1", f.repo, f.conn, f.drafts, compute = StandardTestDispatcher(testScheduler))
        vm.saveQuestion("toolu_1", Picks().toggle(store, 0, "Files"), page = 0)
        advanceUntilIdle()
        vm.answer(cardOf("toolu_1"), "Files")
        advanceUntilIdle()
        // They go once the question is no longer open: until then the answer can be taken back.
        assertEquals(Picks().toggle(store, 0, "Files"), vm.questionDraft("toolu_1")?.picks)
    }

    @Test
    fun nothingPickedKeepsNothing() = runTest {
        val f = fleet()
        val vm = SessionDetailViewModel("s1", f.repo, f.conn, f.drafts, compute = StandardTestDispatcher(testScheduler))
        vm.saveQuestion("toolu_1", Picks().toggle(store, 0, "Files"), page = 0)
        vm.saveQuestion("toolu_1", Picks(), page = 0)
        advanceUntilIdle()
        assertNull(f.drafts.questionDraft("s1"))
    }

    @Test
    fun picksGoOnceTheirQuestionIsNoLongerOpen() {
        // Another question is open now: the saved picks were for one that went.
        assertTrue(questionDraftStale("toolu_1", open = "toolu_2", settled = true))
        assertTrue(questionDraftStale("toolu_1", open = "toolu_2", settled = false))
        // No question open in a transcript the server sent: answered elsewhere, or the turn ended.
        assertTrue(questionDraftStale("toolu_1", open = null, settled = true))
        // Still loading (or the device's copy shows): no card yet, but the question may well be open.
        assertFalse(questionDraftStale("toolu_1", open = null, settled = false))
        assertFalse(questionDraftStale("toolu_1", open = "toolu_1", settled = true))
    }
}
