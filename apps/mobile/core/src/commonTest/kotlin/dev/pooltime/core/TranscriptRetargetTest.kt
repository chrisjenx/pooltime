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
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlin.test.Test
import kotlin.test.assertEquals

/** A session followed to a new id: its live transcript is asked for under that id, from where it was. */
class TranscriptRetargetTest {
    private val creds = Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")

    @Test
    fun theLiveTranscriptFollowsTheSessionToItsNewId() = runTest {
        val asked = mutableListOf<Pair<String, String?>>()
        val engine = testEngine(testScheduler) { req ->
            asked += req.url.encodedPath to req.url.parameters["after"]
            if (asked.size > 2) awaitCancellation()
            val history = """{"entries":[{"uuid":"e1","role":"assistant","blocks":[{"type":"text","text":"hi"}]}],"after":900}"""
            respond(ByteReadChannel("event: history\ndata: $history\n\n"), HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "text/event-stream"))
        }
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(store) { s, _, t -> FleetApi(engine, s, t) }
        val r = TranscriptRepository(conn, "first-id", backgroundScope, io = StandardTestDispatcher(testScheduler))
        r.start()
        runCurrent()
        r.retarget("resumed-id")
        runCurrent()
        assertEquals("resumed-id", r.sessionId)
        val (path, after) = asked.last()
        assertEquals(true, path.contains("/resumed-id/"), path)
        assertEquals("900", after, "from where it was")
        assertEquals(true, asked.first().first.contains("/first-id/"))
        assertEquals(listOf("e1"), r.state.value.entries.map { it.uuid })
    }
}
