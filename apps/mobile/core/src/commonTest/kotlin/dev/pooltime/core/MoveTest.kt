package dev.pooltime.core

import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.MoveStep
import dev.pooltime.core.proto.Moving
import dev.pooltime.core.proto.ProfileInfo
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.sessions.MovePhase
import dev.pooltime.core.sessions.MoveTone
import dev.pooltime.core.sessions.canMove
import dev.pooltime.core.sessions.moveBlocked
import dev.pooltime.core.sessions.moveChoices
import dev.pooltime.core.sessions.moveNote
import dev.pooltime.core.sessions.movePhase
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryStore
import io.ktor.client.engine.mock.respond
import io.ktor.client.engine.mock.toByteArray
import io.ktor.client.request.HttpRequestData
import io.ktor.http.HttpMethod
import io.ktor.http.HttpStatusCode
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.boolean
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

class MoveTest {
    private val creds = Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")
    private val seen = mutableListOf<Pair<HttpRequestData, String>>()

    private fun moving(step: MoveStep, detail: String? = null, error: String? = null) =
        Moving(moveId = "m0123456789abcdef", to = "mini-1", from = "laptop", step = step, detail = detail, error = error)

    @Test
    fun moveSendsTargetAndForce() = runTest {
        val engine = testEngine(testScheduler) { req ->
            seen += req to req.body.toByteArray().decodeToString()
            if (req.url.encodedPath.endsWith("/move")) {
                respond("""{"move_id":"m0123456789abcdef","to":"mini-1"}""", HttpStatusCode.Accepted)
            } else {
                respond("""{"error":"machine mini-1 is offline"}""", HttpStatusCode.Conflict)
            }
        }
        val api = FleetApi(engine, creds.server, creds.token)
        val started = api.move("s 1", "@remote")
        assertEquals("m0123456789abcdef", started.moveId)
        assertEquals("mini-1", started.to)
        val (req, body) = seen.single()
        assertEquals(HttpMethod.Post, req.method)
        assertEquals("/fleet/v1/sessions/s%201/move", req.url.encodedPath)
        val sent = Json.parseToJsonElement(body).jsonObject
        assertEquals("@remote", sent["to"]!!.jsonPrimitive.content)
        assertFalse(sent["force"]!!.jsonPrimitive.boolean)
        api.move("s1", "mini-1", force = true)
        assertTrue(Json.parseToJsonElement(seen.last().second).jsonObject["force"]!!.jsonPrimitive.boolean)
        // A refusal says why.
        val refused = FleetApi(testEngine(testScheduler) { respond("""{"error":"machine mini-1 is offline"}""", HttpStatusCode.Conflict) }, creds.server, creds.token)
        val e = assertFailsWith<ApiError.Server> { refused.move("s1", "mini-1") }
        assertEquals(409, e.status)
        assertEquals("machine mini-1 is offline", e.message)
    }

    @Test
    fun movingSessionShowsStep() {
        val snap = FleetJson.decodeFromString(
            Snapshot.serializer(),
            """{"sessions":[
                {"machine":"laptop","session_id":"a","moving":{"move_id":"m0123456789abcdef","to":"mini-1","from":"laptop","step":"winding_down","started_at":"2026-12-19T10:00:00Z"}},
                {"machine":"mini-1","session_id":"b","moved_from":"laptop"},
                {"machine":"laptop","session_id":"c","moving":{"move_id":"m0123456789abcdef","to":"mini-1","from":"laptop","step":"teleporting","started_at":"2026-12-19T10:00:00Z"}},
                {"machine":"laptop","session_id":"d"}
            ]}""",
        )
        val (a, b, c, d) = snap.sessions
        val windingDown = a.moving!!
        assertEquals(MoveStep.WindingDown, windingDown.step)
        assertEquals("moving → mini-1 · winding down", moveNote(windingDown).text)
        assertEquals(MoveTone.Busy, moveNote(windingDown).tone)
        assertEquals("laptop", b.movedFrom)
        assertNull(b.moving)
        // A newer server's step doesn't break the list.
        val newer = c.moving!!
        assertEquals(MoveStep.Unknown, newer.step)
        assertEquals(MovePhase.Abortable, movePhase(newer.step))
        assertNull(d.moving)

        // Progress or a warning shows as a warning; an error in red.
        assertEquals(MoveTone.Warning, moveNote(moving(MoveStep.Cloning, detail = "cloning 40%")).tone)
        assertEquals("moving → mini-1 · cloning · cloning 40%", moveNote(moving(MoveStep.Cloning, detail = "cloning 40%")).text)
        val failed = moveNote(moving(MoveStep.Aborted, error = "mini-1 ran out of disk", detail = "ignored"))
        assertEquals("move failed: mini-1 ran out of disk", failed.text)
        assertEquals(MoveTone.Error, failed.tone)
        val warned = moveNote(moving(MoveStep.Done, detail = "schedule not restored"))
        assertEquals("moved from laptop · schedule not restored", warned.text)
        assertEquals(MoveTone.Warning, warned.tone)
        assertEquals(MoveTone.Quiet, moveNote(moving(MoveStep.Done)).tone)
        assertEquals(MovePhase.Committed, movePhase(MoveStep.Resuming))
        assertEquals(MovePhase.Over, movePhase(MoveStep.Failed))
    }

    @Test
    fun abortMoveCallsAbort() = runTest {
        val gate = CompletableDeferred<Unit>()
        val engine = testEngine(testScheduler) { req ->
            seen += req to req.body.toByteArray().decodeToString()
            val path = req.url.encodedPath
            when {
                path.endsWith("/sessions") -> respond(
                    """{"sessions":[{"machine":"laptop","session_id":"a","moving":{"move_id":"m0123456789abcdef","to":"mini-1","from":"laptop","step":"packing","started_at":"2026-12-19T10:00:00Z"}}]}""",
                    HttpStatusCode.OK,
                )
                path.endsWith("/abort") -> {
                    gate.await()
                    respond("""{"id":"m0123456789abcdef","session_id":"a","from":"laptop","to":"mini-1","state":"aborting"}""", HttpStatusCode.OK)
                }
                else -> respond("{}", HttpStatusCode.NotFound)
            }
        }
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(store) { srv, _, t -> FleetApi(engine, srv, t) }
        val repo = SessionsRepository(conn, backgroundScope, settleMs = 1_000, clock = { testScheduler.currentTime })
        repo.refresh()
        repo.stop()
        val job = backgroundScope.launch { repo.abortMove("a", "m0123456789abcdef") }
        runCurrent()
        // Shown aborting while the call is in flight.
        assertEquals(MoveStep.Aborting, repo.state.value.snapshot!!.sessions.single().moving!!.step)
        gate.complete(Unit)
        job.join()
        val (req, _) = seen.last()
        assertEquals(HttpMethod.Post, req.method)
        assertEquals("/fleet/v1/moves/m0123456789abcdef/abort", req.url.encodedPath)
    }

    @Test
    fun moveShowsAtOnceUntilTheServerSaysWhereItIs() = runTest {
        val engine = testEngine(testScheduler) { req ->
            when {
                req.url.encodedPath.endsWith("/sessions") -> respond("""{"sessions":[{"machine":"laptop","session_id":"a"}]}""", HttpStatusCode.OK)
                else -> respond("""{"error":"the session is already on laptop"}""", HttpStatusCode.Conflict)
            }
        }
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(store) { srv, _, t -> FleetApi(engine, srv, t) }
        val repo = SessionsRepository(conn, backgroundScope, settleMs = 1_000, clock = { testScheduler.currentTime })
        repo.refresh()
        repo.stop()
        // Refused: the row is as it was.
        assertTrue(runCatching { repo.move("a", "laptop") }.isFailure)
        assertNull(repo.state.value.snapshot!!.sessions.single().moving)
    }

    private val laptop = MachineInfo(
        name = "laptop",
        online = true,
        location = "local",
        capabilities = listOf(Capability.MOVE),
        profiles = listOf(ProfileInfo(id = "work")),
    )
    private val fleet = Snapshot(
        machines = listOf(
            laptop,
            laptop.copy(name = "mini-1", location = null),
            laptop.copy(name = "mini-2", location = null, online = false),
            laptop.copy(name = "mini-3", location = null, profiles = listOf(ProfileInfo(id = "home"))),
            laptop.copy(name = "mini-4", location = null, capabilities = emptyList()),
            laptop.copy(name = "desk", location = "local"),
        ),
        serverCapabilities = listOf(ServerCapability.MOVE),
    )
    private val session = FleetSession(machine = "laptop", sessionId = "a", profile = "work")

    @Test
    fun moveTargetsAreOtherOnlineMachinesServingTheProfile() {
        val choices = moveChoices(fleet, session)
        assertEquals(listOf("@remote", "@local", "mini-1", "desk"), choices.map { it.to })
        assertEquals("the server picks: mini-1", choices[0].detail)
        assertEquals("the server picks: desk", choices[1].detail)
        // Only remote machines left: no local choice.
        val alone = fleet.copy(machines = fleet.machines.filter { it.name != "desk" })
        assertEquals(listOf("@remote", "mini-1"), moveChoices(alone, session).map { it.to })
        // A session without a profile can go anywhere online that moves sessions.
        assertEquals(listOf("@remote", "@local", "mini-1", "mini-3", "desk"), moveChoices(fleet, session.copy(profile = null)).map { it.to })
    }

    @Test
    fun moveIsHiddenWithoutTheServersCapability() {
        assertTrue(canMove(fleet))
        assertFalse(canMove(fleet.copy(serverCapabilities = emptyList())))
        assertNull(moveBlocked(fleet, session))
        // The session's own machine must move sessions too: offered, but saying why not.
        assertEquals("Update pooltime on mini-4 to move its sessions.", moveBlocked(fleet, session.copy(machine = "mini-4")))
        val alone = fleet.copy(machines = listOf(laptop))
        assertEquals("No other online machine can take it.", moveBlocked(alone, session))
    }
}
