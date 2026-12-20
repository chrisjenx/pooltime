package dev.pooltime.core

import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.ApprovalFile
import dev.pooltime.core.proto.FetchApproval
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.sessions.approvalExpiry
import dev.pooltime.core.sessions.approvalTitle
import dev.pooltime.core.sessions.sizeWords
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryStore
import io.ktor.client.engine.mock.respond
import io.ktor.client.engine.mock.toByteArray
import io.ktor.client.request.HttpRequestData
import io.ktor.http.HttpMethod
import io.ktor.http.HttpStatusCode
import kotlinx.coroutines.test.runTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertTrue

class ApprovalsTest {
    private val creds = Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "view")

    private val request = FetchApproval(
        id = "a0123456789abcdef",
        requester = "laptop",
        sessionName = "fix login",
        target = "mini-1",
        files = listOf(ApprovalFile("/Users/me/.claude-work/product-feedback/notes.md", 2_345)),
        reason = "it is in a Claude Code folder",
        expiresAt = 1_000_000,
    )

    @Test
    fun wording() {
        assertEquals("Fix login on laptop asks for a file from mini-1", approvalTitle(request))
        assertEquals("A session on laptop asks for 2 files from mini-1", approvalTitle(request.copy(sessionName = null, files = request.files + request.files)))
        assertEquals("812 B", sizeWords(812))
        assertEquals("3 KiB", sizeWords(2_345))
        assertEquals("3.2 MiB", sizeWords(3_355_443))
        assertEquals("expires in 2 min", approvalExpiry(request, 1_000_000 - 61_000))
        assertEquals("expired", approvalExpiry(request, 1_000_000))
    }

    @Test
    fun answeringPostsOnceAndTheCardGoes() = runTest {
        val seen = mutableListOf<Pair<HttpRequestData, String>>()
        var answered = false
        val engine = testEngine(testScheduler) { req ->
            seen += req to req.body.toByteArray().decodeToString()
            val path = req.url.encodedPath
            when {
                path.endsWith("/sessions") -> respond(
                    """{"machines":[],"sessions":[],"approvals":[{"id":"a0123456789abcdef","requester":"laptop","target":"mini-1","files":[{"path":"/x/a.md","size":3}],"expires_at":1}]}""",
                    HttpStatusCode.OK,
                )
                path.endsWith("/approvals/a0123456789abcdef") && !answered -> {
                    answered = true
                    respond("""{"id":"a0123456789abcdef","decision":"approved"}""", HttpStatusCode.OK)
                }
                else -> respond("""{"error":"no such file request is open"}""", HttpStatusCode.NotFound)
            }
        }
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(store) { srv, _, t -> FleetApi(engine, srv, t) }
        val repo = SessionsRepository(conn, backgroundScope, settleMs = 1_000, clock = { testScheduler.currentTime })
        repo.refresh()
        repo.stop()
        assertEquals(1, repo.state.value.snapshot!!.approvals.size)
        repo.answerApproval("a0123456789abcdef", true)
        val (req, body) = seen.last()
        assertEquals(HttpMethod.Post, req.method)
        assertEquals("/fleet/v1/approvals/a0123456789abcdef", req.url.encodedPath)
        assertEquals("""{"approve":true}""", body)
        assertTrue(repo.state.value.snapshot!!.approvals.isEmpty())
        // A second answer (answered elsewhere, expired) is refused, saying so.
        assertFailsWith<ApiError> { repo.answerApproval("a0123456789abcdef", false) }
    }
}
