package dev.pooltime.core

import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.TranscriptRepository
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.transcript.PREFETCH_ROWS
import dev.pooltime.core.transcript.wantsOlder
import io.ktor.client.engine.mock.respond
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import io.ktor.utils.io.ByteReadChannel
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Paging back through a session's history: one request at a time, to the start, errors and retry, resets. */
class HistoryPagingTest {
    private val creds = Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")
    private val sseHeaders = headersOf(HttpHeaders.ContentType, "text/event-stream")
    private val json = headersOf(HttpHeaders.ContentType, "application/json")

    private fun entry(uuid: String) = """{"uuid":"$uuid","role":"assistant","blocks":[{"type":"text","text":"$uuid"}]}"""
    private fun sse(vararg events: Pair<String, String>) = ByteReadChannel(events.joinToString("") { (e, d) -> "event: $e\ndata: $d\n\n" })

    /** A server whose stream sends [histories] in turn (one per connection) and answers pages with [page]. */
    private fun TestScope.repo(histories: List<String>, page: suspend (before: Long) -> Pair<HttpStatusCode, String>): Pair<TranscriptRepository, MutableList<Long>> {
        val pages = mutableListOf<Long>()
        var streams = 0
        val engine = testEngine(testScheduler) { req ->
            if (req.url.encodedPath.endsWith("/transcript")) {
                val h = histories.getOrNull(streams++) ?: return@testEngine respond("{}", HttpStatusCode.ServiceUnavailable, json)
                respond(sse("history" to h), HttpStatusCode.OK, sseHeaders)
            } else {
                val before = req.url.parameters["before"]!!.toLong()
                pages += before
                val (status, body) = page(before)
                respond(body, status, json)
            }
        }
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(store) { s, _, t -> FleetApi(engine, s, t) }
        val r = TranscriptRepository(conn, "s-1", backgroundScope, io = kotlinx.coroutines.test.StandardTestDispatcher(testScheduler))
        r.start()
        runCurrent()
        return r to pages
    }

    @Test
    fun theListWantsOlderPagesOnlyNearTheTopWhenNothingIsInTheWay() {
        assertTrue(wantsOlder(0, canLoadOlder = true, loading = false, failed = false))
        assertTrue(wantsOlder(PREFETCH_ROWS - 1, canLoadOlder = true, loading = false, failed = false))
        assertFalse(wantsOlder(PREFETCH_ROWS, canLoadOlder = true, loading = false, failed = false))
        assertFalse(wantsOlder(0, canLoadOlder = false, loading = false, failed = false), "at the start")
        assertFalse(wantsOlder(0, canLoadOlder = true, loading = true, failed = false), "one at a time")
        assertFalse(wantsOlder(0, canLoadOlder = true, loading = false, failed = true), "not after a failure (Retry)")
    }

    @Test
    fun pagesGoBackOneAtATimeUntilTheStart() = runTest {
        val (r, pages) = repo(listOf("""{"entries":[${entry("e5")}],"before":500,"after":900}""")) { before ->
            when (before) {
                500L -> HttpStatusCode.OK to """{"entries":[${entry("e3")},${entry("e4")}],"before":300}"""
                300L -> HttpStatusCode.OK to """{"entries":[${entry("e1")},${entry("e2")}],"before":null}"""
                else -> HttpStatusCode.NotFound to "{}"
            }
        }
        // Two asks while one is in flight: one request.
        backgroundScope.launch { r.loadOlder() }
        backgroundScope.launch { r.loadOlder() }
        runCurrent()
        assertEquals(listOf(500L), pages)
        assertEquals(listOf("e3", "e4", "e5"), r.state.value.entries.map { it.uuid })
        assertEquals(300L, r.state.value.before)
        assertEquals(1, r.state.value.olderLoads)
        assertFalse(r.state.value.loadingOlder)
        r.loadOlder()
        runCurrent()
        assertEquals(listOf("e1", "e2", "e3", "e4", "e5"), r.state.value.entries.map { it.uuid })
        assertNull(r.state.value.before)
        // At the start: nothing more is asked for.
        r.loadOlder()
        runCurrent()
        assertEquals(listOf(500L, 300L), pages)
        assertEquals(2, r.state.value.olderLoads)
    }

    @Test
    fun aPageThatDoesNotGoBackIsTheStartAndAnEmptyOneStillCounts() = runTest {
        val (r, pages) = repo(listOf("""{"entries":[${entry("e5")}],"before":500,"after":900}""")) { before ->
            when (before) {
                // Only dead rows there: nothing to show, but it moved back.
                500L -> HttpStatusCode.OK to """{"entries":[],"before":400}"""
                // The same position again: treated as the start rather than asked forever.
                else -> HttpStatusCode.OK to """{"entries":[${entry("e4")}],"before":400}"""
            }
        }
        r.loadOlder()
        runCurrent()
        assertEquals(400L, r.state.value.before)
        assertEquals(1, r.state.value.olderLoads, "an empty page still ends a round, so the list looks again")
        r.loadOlder()
        runCurrent()
        assertNull(r.state.value.before)
        assertEquals(listOf(500L, 400L), pages)
    }

    @Test
    fun aFailedPageStopsAskingUntilRetry() = runTest {
        var fail = true
        val (r, pages) = repo(listOf("""{"entries":[${entry("e5")}],"before":500,"after":900}""")) {
            if (fail) HttpStatusCode.BadGateway to """{"error":"the agent did not answer"}"""
            else HttpStatusCode.OK to """{"entries":[${entry("e4")}],"before":100}"""
        }
        r.loadOlder()
        runCurrent()
        assertEquals("the agent did not answer", r.state.value.olderError)
        assertEquals(1, r.state.value.olderLoads)
        r.loadOlder()
        runCurrent()
        assertEquals(1, pages.size, "no hammering after a failure")
        fail = false
        r.retryOlder()
        runCurrent()
        assertNull(r.state.value.olderError)
        assertEquals(listOf("e4", "e5"), r.state.value.entries.map { it.uuid })
        assertEquals(100L, r.state.value.before)
    }

    @Test
    fun aPageThatLandsAfterAResetIsDropped() = runTest {
        val gate = CompletableDeferred<Unit>()
        val (r, pages) = repo(
            listOf(
                """{"entries":[${entry("e5")}],"before":500,"after":900}""",
                // A rewind: the server starts over with the newest page.
                """{"entries":[${entry("e2")}],"before":200,"after":400,"reset":true}""",
            ),
        ) {
            gate.await()
            HttpStatusCode.OK to """{"entries":[${entry("e4")}],"before":300}"""
        }
        backgroundScope.launch { r.loadOlder() }
        runCurrent()
        assertTrue(r.state.value.loadingOlder)
        // The stream ended; it reconnects and gets the reset page.
        advanceTimeBy(1_001)
        runCurrent()
        assertEquals(listOf("e2"), r.state.value.entries.map { it.uuid })
        gate.complete(Unit)
        runCurrent()
        assertEquals(listOf("e2"), r.state.value.entries.map { it.uuid }, "the old history's page is not mixed in")
        assertEquals(200L, r.state.value.before)
        assertFalse(r.state.value.loadingOlder)
        assertEquals(1, r.state.value.olderLoads)
        // Paging goes on from the new history.
        r.loadOlder()
        runCurrent()
        assertEquals(listOf(500L, 200L), pages)
    }
}
