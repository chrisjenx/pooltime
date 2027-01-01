package dev.pooltime.core

import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.transcript.Picks
import dev.pooltime.core.transcript.Question
import dev.pooltime.core.transcript.QuestionOption
import dev.pooltime.core.transcript.answerText
import dev.pooltime.core.vm.SessionDetailViewModel
import io.ktor.client.engine.mock.respond
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpStatusCode
import io.ktor.http.content.OutgoingContent
import io.ktor.http.headersOf
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/**
 * The question card and the composer are separate inputs: submitting the card sends only its picks
 * (and Other's own text when Other is chosen), and leaves what is typed in the composer alone; the
 * composer never fills or picks Other.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class ComposerVsQuestionTest {
    private val creds = Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")

    @AfterTest
    fun tearDown() = Dispatchers.resetMain()

    private val question = Question(
        "Which redirect should win?",
        "Redirect",
        multiSelect = false,
        options = listOf(QuestionOption("The next parameter", null, false), QuestionOption("The saved return path", null, false)),
    )

    @Test
    fun submittingTheCardSendsOnlyItsPicksAndLeavesTheComposerDraft() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val sent = ArrayList<Pair<String, String>>()
        val engine = testEngine(testScheduler) { req ->
            val body = (req.body as? OutgoingContent.ByteArrayContent)?.bytes()?.decodeToString().orEmpty()
            sent += req.url.encodedPath to body
            respond("""{"machine":"mini-1","result":{"ok":true}}""", HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "application/json"))
        }
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(store) { s, _, t -> FleetApi(engine, s, t) }
        val repo = SessionsRepository(conn, backgroundScope)
        val drafts = DraftStore(testDriver(), backgroundScope)
        val vm = SessionDetailViewModel("s1", repo, conn, drafts, compute = StandardTestDispatcher(testScheduler), outbox = liveOutbox(repo, backgroundScope, asks = "toolu_1"))

        // The user types in the composer while the card is open…
        vm.onComposer("Also check the tests", 20)
        // …then picks an option on the card and submits it.
        val picks = Picks().toggle(question, 0, "The next parameter")
        vm.answer(cardOf("toolu_1"), answerText(listOf(question), picks))
        advanceUntilIdle()

        val reply = sent.single { it.first.endsWith("/sessions/s1/reply") }.second
        assertTrue("The next parameter" in reply, reply)
        assertFalse("Also check the tests" in reply, reply)
        // The composer and its draft are untouched.
        assertEquals("Also check the tests", vm.ui.value.reply)
        drafts.flush()
        assertEquals("Also check the tests", drafts.load(DraftKeys.session("s1")).text)
    }

    @Test
    fun otherIsOnlyWhatIsTypedInOther() {
        // Other chosen with its own text: that text, not anything else.
        val withOther = Picks().typeOther(question, 0, "Neither, use the referrer")
        assertEquals("Neither, use the referrer", answerText(listOf(question), withOther))
        // Typing in Other and then picking an option: the option alone (single choice).
        val switched = withOther.toggle(question, 0, "The saved return path")
        assertEquals("The saved return path", answerText(listOf(question), switched))
    }
}
