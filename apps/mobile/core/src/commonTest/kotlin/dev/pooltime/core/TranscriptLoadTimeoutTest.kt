package dev.pooltime.core

import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.TranscriptRepository
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryStore
import io.ktor.client.engine.mock.respond
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import io.ktor.utils.io.ByteReadChannel
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlin.time.Duration.Companion.seconds

/**
 * The conversation never spins forever: a first page that doesn't come (a machine that holds the
 * read, a server that answers with an error) is said so, with Retry, which asks again at once.
 */
class TranscriptLoadTimeoutTest {
    private val creds = Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")
    private val history = """{"entries":[{"uuid":"e1","role":"assistant","blocks":[{"type":"text","text":"hi"}]}],"after":900}"""

    private fun conn(engine: io.ktor.client.engine.HttpClientEngine): ConnectionRepository {
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        return ConnectionRepository(store) { s, _, t -> FleetApi(engine, s, t) }
    }

    @Test
    fun aFirstPageThatNeverComesIsSaidSoAndRetryAsksAgain() = runTest {
        var asked = 0
        var answer = false
        val engine = testEngine(testScheduler) { _ ->
            asked++
            if (!answer) awaitCancellation()
            respond(ByteReadChannel("event: history\ndata: $history\n\n"), HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "text/event-stream"))
        }
        val r = TranscriptRepository(conn(engine), "s1", backgroundScope, loadTimeout = 30.seconds, io = StandardTestDispatcher(testScheduler))
        r.start()
        runCurrent()
        assertNull(r.state.value.loadError, "still waiting")
        advanceTimeBy(31.seconds)
        runCurrent()
        assertEquals(false, r.state.value.loaded)
        val e = assertNotNull(r.state.value.loadError, "the spinner gives way to an error")
        assertTrue(e.contains("30 s"), e)

        answer = true
        val before = asked
        r.retry()
        runCurrent()
        assertTrue(asked > before, "Retry asks again at once")
        assertEquals(true, r.state.value.loaded)
        assertNull(r.state.value.loadError)
        assertEquals(listOf("e1"), r.state.value.entries.map { it.uuid })
    }

    @Test
    fun aFirstPageTheServerRefusesShowsWhy() = runTest {
        val engine = testEngine(testScheduler) { _ ->
            respond(ByteReadChannel("""{"error":"machine laptop did not answer in time"}"""), HttpStatusCode.GatewayTimeout, headersOf(HttpHeaders.ContentType, "application/json"))
        }
        val r = TranscriptRepository(conn(engine), "s1", backgroundScope, io = StandardTestDispatcher(testScheduler))
        r.start()
        runCurrent()
        val e = assertNotNull(r.state.value.loadError, "not a silent spinner")
        assertTrue(e.contains("did not answer in time"), e)
        assertEquals(false, r.state.value.loaded)
    }
}
