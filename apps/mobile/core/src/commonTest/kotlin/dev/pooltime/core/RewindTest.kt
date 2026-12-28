package dev.pooltime.core

import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.fixtures.Fixtures
import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.CommandOutcome
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.RewindMode
import dev.pooltime.core.proto.RewindPoints
import dev.pooltime.core.proto.RewindRequest
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.proto.RewindOutcome
import dev.pooltime.core.rewind.RewindAvailability
import dev.pooltime.core.rewind.RewindComposer
import dev.pooltime.core.rewind.RewindSheet
import dev.pooltime.core.rewind.SessionRewind
import dev.pooltime.core.rewind.isBusyRefusal
import dev.pooltime.core.rewind.newestFirst
import dev.pooltime.core.rewind.promptForComposer
import dev.pooltime.core.rewind.rewindAvailability
import dev.pooltime.core.rewind.sentence
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.vm.SessionDetailViewModel
import io.ktor.client.engine.mock.MockRequestHandleScope
import io.ktor.client.engine.mock.respond
import io.ktor.client.request.HttpRequestData
import io.ktor.client.request.HttpResponseData
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpMethod
import io.ktor.http.HttpStatusCode
import io.ktor.http.content.OutgoingContent
import io.ktor.http.headersOf
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** The rewind models (from the Rust types' fixtures), its client calls, and the picker's steps. */
@OptIn(ExperimentalCoroutinesApi::class)
class RewindTest {
    private val creds = Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")
    private val json = headersOf(HttpHeaders.ContentType, "application/json")
    private val points = FleetJson.decodeFromString(RewindPoints.serializer(), Fixtures.rewindPointsJson)
    private val sid = "a1b20001-8b4d-4c7a-9e21-5d0b7a9c3f6c"

    @AfterTest
    fun tearDown() = Dispatchers.resetMain()

    // --- Models

    @Test
    fun pointsParseFromTheFixture() {
        assertTrue(points.supported)
        assertNull(points.unsupported)
        assertEquals("2.1.346", points.ccVersion)
        assertFalse(points.busy)
        assertEquals(4, points.points.size)
        val (compacted, first, withImage, long) = points.points
        // Before a compaction: listed, but neither mode.
        assertTrue(compacted.disabled)
        assertTrue(compacted.conversationUnavailable!!.contains("compacted"))
        // The first prompt: only its code.
        assertFalse(first.allows(RewindMode.Conversation))
        assertTrue(first.allows(RewindMode.Code))
        assertFalse(first.allows(RewindMode.Both))
        assertTrue(first.whyNot(RewindMode.Both)!!.contains("first message"))
        assertEquals(listOf("src/auth.rs", "tests/redirect.rs"), first.files)
        // Images and files outside the checkout.
        assertEquals(1, withImage.images)
        assertEquals(listOf("../shared/config.toml"), withImage.uncovered)
        assertTrue(withImage.allows(RewindMode.Both))
        assertNull(withImage.whyNot(RewindMode.Both))
        // A cut preview; no snapshot.
        assertTrue(long.truncated)
        assertTrue(long.conversation && !long.code)
        assertEquals("Claude Code has no file snapshot for this message", long.whyNot(RewindMode.Code))
        // The picker lists them newest first, like Claude Code.
        assertEquals(long.uuid, points.newestFirst().first().uuid)
    }

    @Test
    fun unsupportedPointsAndUnknownFieldsAndModes() {
        val u = FleetJson.decodeFromString(RewindPoints.serializer(), Fixtures.rewindPointsUnsupportedJson)
        assertFalse(u.supported)
        assertTrue(u.unsupported!!.contains("any_claude_version"))
        assertTrue(u.points.isEmpty())
        // Missing optionals take defaults; fields and modes from a newer server are ignored.
        val lean = FleetJson.decodeFromString(
            RewindPoints.serializer(),
            """{"supported":true,"future":{"x":1},"points":[{"uuid":"u","text":"t","conversation":true,"code":true,"new_field":2}]}""",
        )
        assertEquals(0, lean.points.single().images)
        assertTrue(lean.points.single().files.isEmpty())
        val outcome = FleetJson.decodeFromString(CommandOutcome.serializer(), """{"machine":"m","result":{"ok":true,"rewind":{"mode":"branch","prompt":"p"}}}""")
        assertEquals(RewindMode.Unknown, outcome.result.rewind!!.mode)
        assertTrue(outcome.result.rewind!!.restore.isEmpty())
    }

    @Test
    fun outcomesParseFromTheFixtures() {
        val dry = FleetJson.decodeFromString(CommandOutcome.serializer(), Fixtures.rewindDryRunJson).result.rewind!!
        assertTrue(dry.dryRun)
        assertNull(dry.safetyRef)
        assertEquals(RewindMode.Both, dry.mode)
        assertEquals(2, dry.restore.size)
        assertEquals(listOf("tests/redirect.rs"), dry.delete)
        val done = FleetJson.decodeFromString(CommandOutcome.serializer(), Fixtures.rewindOutcomeJson).result.rewind!!
        assertFalse(done.dryRun)
        assertTrue(done.restarted)
        assertTrue(done.safetyRef!!.startsWith("refs/pooltime/rewind/"))
        assertEquals(40, done.safetyCommit!!.length)
        val failed = FleetJson.decodeFromString(CommandOutcome.serializer(), Fixtures.rewindErrorJson).result
        assertFalse(failed.ok)
        assertTrue(failed.error!!.contains("refs/pooltime/rewind/"))
    }

    @Test
    fun theComposerGetsThePromptWithoutImageTags() {
        assertEquals("This screenshot shows the bug\nand the redirect loops", promptForComposer("This screenshot shows the bug [Image #1]\nand the redirect loops"))
        assertEquals("Compare these\nwhich is better?", promptForComposer("Compare these\n[Image #1]\n[Image #2]\nwhich is better?"))
        assertEquals("a b", promptForComposer("a [Image #3] b"))
        // The path the agent appends for an image sent from the phone goes too.
        assertEquals("Look at this\nand fix it", promptForComposer("Look at this [Image #1]\nand fix it [Image: source: /tmp/pooltime-images/0a1b2c3d-1.png]"))
        assertEquals("Two", promptForComposer("Two [Image: source: /tmp/pooltime-images/aa-1.png] [Image: source: /tmp/pooltime-images/aa-2.png]"))
        assertEquals("  indented\n\nkept", promptForComposer("  indented\n\nkept"))
    }

    @Test
    fun availabilityComesFromTheCapabilityThenThePoints() {
        assertEquals(RewindAvailability.Unknown, rewindAvailability(null, null))
        val old = MachineInfo(name = "mini-2", capabilities = listOf("reply"))
        assertIs<RewindAvailability.Unavailable>(rewindAvailability(old, points)).also { assertTrue("Update pooltime on mini-2" in it.reason) }
        val m = MachineInfo(name = "mini-1", capabilities = listOf("reply", "rewind"))
        assertEquals(RewindAvailability.Available, rewindAvailability(m, null))
        assertEquals(RewindAvailability.Available, rewindAvailability(m, points))
        val u = FleetJson.decodeFromString(RewindPoints.serializer(), Fixtures.rewindPointsUnsupportedJson)
        val why = assertIs<RewindAvailability.Unavailable>(rewindAvailability(m, u)).reason
        assertTrue(why.startsWith("Rewind is tested with Claude Code"), why)
        assertTrue(why.endsWith("."), why)
        assertEquals("It is the first.", sentence("it is the first"))
        assertTrue(isBusyRefusal("mini-1: the session is in the middle of a turn; a rewind would stop it"))
    }

    // --- Client

    private class Call(val method: HttpMethod, val path: String, val body: String)

    private fun TestScope.api(calls: MutableList<Call>, handler: suspend MockRequestHandleScope.(Call) -> HttpResponseData): FleetApi {
        val engine = testEngine(testScheduler) { req: HttpRequestData ->
            val body = (req.body as? OutgoingContent.ByteArrayContent)?.bytes()?.decodeToString().orEmpty()
            val c = Call(req.method, req.url.encodedPath, body)
            calls += c
            handler(c)
        }
        return FleetApi(engine, creds.server, creds.token)
    }

    @Test
    fun clientCallsTheRoutes() = runTest {
        val calls = mutableListOf<Call>()
        val a = api(calls) { c ->
            when {
                c.path.endsWith("/rewind-points") -> respond(Fixtures.rewindPointsJson, HttpStatusCode.OK, json)
                Json.parseToJsonElement(c.body).jsonObject["dry_run"]!!.jsonPrimitive.content == "true" -> respond(Fixtures.rewindDryRunJson, HttpStatusCode.OK, json)
                else -> respond(Fixtures.rewindOutcomeJson, HttpStatusCode.OK, json)
            }
        }
        assertEquals(4, a.rewindPoints(sid).points.size)
        assertEquals(HttpMethod.Get, calls[0].method)
        assertEquals("/fleet/v1/sessions/$sid/rewind-points", calls[0].path)

        val dry = a.rewind(sid, RewindRequest("u3", RewindMode.Code, dryRun = true))
        assertTrue(dry.dryRun)
        assertEquals("/fleet/v1/sessions/$sid/rewind", calls[1].path)
        val body = Json.parseToJsonElement(calls[1].body).jsonObject
        assertEquals("u3", body["message_uuid"]!!.jsonPrimitive.content)
        assertEquals("code", body["mode"]!!.jsonPrimitive.content)
        assertEquals("false", body["force"]!!.jsonPrimitive.content)

        a.rewind(sid, RewindRequest("u3", RewindMode.Both, force = true))
        val real = Json.parseToJsonElement(calls[2].body).jsonObject
        assertEquals("both", real["mode"]!!.jsonPrimitive.content)
        assertEquals("true", real["force"]!!.jsonPrimitive.content)
        assertEquals("false", real["dry_run"]!!.jsonPrimitive.content)
        // A real rewind waits longer than the server does for the agent.
        assertTrue(FleetApi.REWIND_TIMEOUT > 521_000L) // the server's ANSWER_WAIT
    }

    @Test
    fun anAgentErrorIsTheWholeText() = runTest {
        val a = api(mutableListOf()) { respond(Fixtures.rewindErrorJson, HttpStatusCode.OK, json) }
        val e = kotlin.runCatching { a.rewind(sid, RewindRequest("u", RewindMode.Both)) }.exceptionOrNull()
        assertIs<ApiError.Server>(e)
        assertTrue(e.message!!.startsWith("mini-1: The files were restored"), e.message)
        assertTrue(e.message!!.contains("refs/pooltime/rewind/"))
    }

    // --- The steps

    private class Composer(var typed: String = "") : RewindComposer {
        val outs = ArrayList<RewindOutcome?>()
        override fun text() = typed
        override fun put(text: String) { typed = text }
        override fun rewound(out: RewindOutcome?) { outs += out }
    }

    private fun TestScope.flow(calls: MutableList<Call>, drafts: DraftStore? = null, busy: Boolean = false, refuse: Boolean = false): SessionRewind {
        val pts = if (busy) Fixtures.rewindPointsJson.replace("\"busy\": false", "\"busy\": true") else Fixtures.rewindPointsJson
        val a = api(calls) { c ->
            val o = if (c.body.isEmpty()) null else Json.parseToJsonElement(c.body).jsonObject
            when {
                c.path.endsWith("/rewind-points") -> respond(pts, HttpStatusCode.OK, json)
                o!!["dry_run"]!!.jsonPrimitive.content == "true" -> respond(Fixtures.rewindDryRunJson, HttpStatusCode.OK, json)
                refuse && o["force"]!!.jsonPrimitive.content == "false" ->
                    respond("""{"machine":"mini-1","result":{"ok":false,"error":"the session is in the middle of a turn; a rewind would stop it (send force to stop it)"}}""", HttpStatusCode.OK, json)
                else -> respond(Fixtures.rewindOutcomeJson, HttpStatusCode.OK, json)
            }
        }
        return SessionRewind(sid, backgroundScope, { a }, drafts, StandardTestDispatcher(testScheduler))
    }

    private fun bodies(calls: List<Call>) = calls.filter { it.method == HttpMethod.Post }.map { Json.parseToJsonElement(it.body).jsonObject }

    @Test
    fun bothModesDryRunThenRewindAndHandBackThePrompt() = runTest {
        val calls = mutableListOf<Call>()
        val r = flow(calls)
        val composer = Composer()
        r.composer = composer
        r.open()
        assertEquals(RewindSheet.Points(loading = true), r.ui.value.sheet)
        runCurrent()
        assertEquals(RewindSheet.Points(), r.ui.value.sheet)
        // A disabled prompt can't be picked.
        r.pick(r.ui.value.points!!.points[0])
        assertIs<RewindSheet.Points>(r.ui.value.sheet)
        val p = r.ui.value.points!!.points[2]
        r.pick(p)
        assertEquals(RewindSheet.Modes(p), r.ui.value.sheet)
        r.choose(RewindMode.Both)
        val c = assertIs<RewindSheet.Confirm>(r.ui.value.sheet)
        assertTrue(c.previewing && !c.busy)
        runCurrent()
        val ready = assertIs<RewindSheet.Confirm>(r.ui.value.sheet)
        assertFalse(ready.previewing)
        assertEquals(listOf("tests/redirect.rs"), ready.preview!!.delete)
        r.confirm()
        assertNull(r.ui.value.sheet)
        assertEquals(RewindMode.Both, r.ui.value.running!!.mode)
        // No second rewind while one runs.
        r.open()
        assertNull(r.ui.value.sheet)
        runCurrent()
        assertNull(r.ui.value.running)
        assertTrue(r.ui.value.done!!.outcome.safetyRef!!.startsWith("refs/pooltime/rewind/"))
        assertEquals("This screenshot shows the bug\nand the redirect loops", composer.typed)
        assertTrue(r.ui.value.done!!.placed)
        assertEquals(RewindMode.Both, composer.outs.single()!!.mode)
        val posts = bodies(calls)
        assertEquals(listOf("true", "false"), posts.map { it["dry_run"]!!.jsonPrimitive.content })
        assertEquals("false", posts[1]["force"]!!.jsonPrimitive.content)
        // The points are read again after it.
        assertNotNullPoints(r)
    }

    private fun assertNotNullPoints(r: SessionRewind) = assertTrue(r.ui.value.points != null)

    @Test
    fun conversationOnlyGoesAtOnceButABusySessionAsksToStop() = runTest {
        val calls = mutableListOf<Call>()
        val r = flow(calls)
        r.open("0b1c0000-0000-4000-8000-000000000004")
        runCurrent()
        // A long press lands on the prompt's modes.
        val m = assertIs<RewindSheet.Modes>(r.ui.value.sheet)
        assertEquals("0b1c0000-0000-4000-8000-000000000004", m.point.uuid)
        // Code is not available here: choosing it does nothing.
        r.choose(RewindMode.Code)
        assertIs<RewindSheet.Modes>(r.ui.value.sheet)
        r.choose(RewindMode.Conversation)
        assertNull(r.ui.value.sheet)
        runCurrent()
        assertEquals(1, bodies(calls).size)
        assertEquals("conversation", bodies(calls)[0]["mode"]!!.jsonPrimitive.content)

        // Mid-turn (the live state says so): confirm first, then force.
        val calls2 = mutableListOf<Call>()
        val b = flow(calls2)
        b.open("0b1c0000-0000-4000-8000-000000000004")
        runCurrent()
        b.choose(RewindMode.Conversation, liveBusy = true)
        val c = assertIs<RewindSheet.Confirm>(b.ui.value.sheet)
        assertTrue(c.busy && !c.previewing)
        b.confirm()
        runCurrent()
        assertEquals("true", bodies(calls2).single()["force"]!!.jsonPrimitive.content)
    }

    @Test
    fun theAgentSayingBusyOffersStopAndRewind() = runTest {
        val calls = mutableListOf<Call>()
        val r = flow(calls, refuse = true)
        r.open("0b1c0000-0000-4000-8000-000000000004")
        runCurrent()
        r.choose(RewindMode.Conversation)
        runCurrent()
        // Refused (a turn started since the points were read): back to confirm, stopping it this time.
        val c = assertIs<RewindSheet.Confirm>(r.ui.value.sheet)
        assertTrue(c.busy)
        assertNull(r.ui.value.error)
        r.confirm()
        runCurrent()
        assertEquals(listOf("false", "true"), bodies(calls).map { it["force"]!!.jsonPrimitive.content })
        assertTrue(r.ui.value.done != null)
    }

    @Test
    fun aBusySessionFromThePointsConfirmsWithTheDryRun() = runTest {
        val calls = mutableListOf<Call>()
        val r = flow(calls, busy = true)
        r.open("0b1c0000-0000-4000-8000-000000000002")
        runCurrent()
        r.choose(RewindMode.Code)
        runCurrent()
        val c = assertIs<RewindSheet.Confirm>(r.ui.value.sheet)
        assertTrue(c.busy)
        assertTrue(c.preview!!.dryRun)
        // The dry run went without force.
        assertEquals("false", bodies(calls).single()["force"]!!.jsonPrimitive.content)
        r.back()
        assertIs<RewindSheet.Modes>(r.ui.value.sheet)
        r.back()
        assertEquals(RewindSheet.Points(), r.ui.value.sheet)
        r.back()
        assertNull(r.ui.value.sheet)
    }

    @Test
    fun aTargetThatIsNotAPointOrIsDisabledStaysOnTheList() = runTest {
        val r = flow(mutableListOf())
        r.open("not-a-prompt")
        runCurrent()
        assertTrue((r.ui.value.sheet as RewindSheet.Points).note!!.contains("isn't a prompt"))
        r.open("0b1c0000-0000-4000-8000-000000000001")
        runCurrent()
        assertTrue((r.ui.value.sheet as RewindSheet.Points).note!!.contains("compacted"))
    }

    @Test
    fun aFailureShowsTheAgentsText() = runTest {
        val calls = mutableListOf<Call>()
        val a = api(calls) { c ->
            if (c.path.endsWith("/rewind-points")) respond(Fixtures.rewindPointsJson, HttpStatusCode.OK, json)
            else respond(Fixtures.rewindErrorJson, HttpStatusCode.OK, json)
        }
        val r = SessionRewind(sid, backgroundScope, { a }, null, StandardTestDispatcher(testScheduler))
        r.open("0b1c0000-0000-4000-8000-000000000004")
        runCurrent()
        r.choose(RewindMode.Conversation)
        runCurrent()
        assertNull(r.ui.value.running)
        assertNull(r.ui.value.done)
        assertTrue(r.ui.value.error!!.contains("The files were restored; the work tree from before is kept in refs/pooltime/rewind/"))
        r.dismissError()
        assertNull(r.ui.value.error)
    }

    @Test
    fun aCodeRestoreIsNeverConfirmedWithoutItsFileList() = runTest {
        val calls = mutableListOf<Call>()
        val a = api(calls) { c ->
            if (c.path.endsWith("/rewind-points")) respond(Fixtures.rewindPointsJson, HttpStatusCode.OK, json)
            else respond("""{"error":"the agent did not answer"}""", HttpStatusCode.GatewayTimeout, json)
        }
        val r = SessionRewind(sid, backgroundScope, { a }, null, StandardTestDispatcher(testScheduler))
        r.open("0b1c0000-0000-4000-8000-000000000003")
        runCurrent()
        r.choose(RewindMode.Both)
        // While the dry run runs: not ready.
        assertFalse((r.ui.value.sheet as RewindSheet.Confirm).ready)
        r.confirm()
        runCurrent()
        // It failed: still not ready, and confirming sends nothing (only the dry run went).
        val c = assertIs<RewindSheet.Confirm>(r.ui.value.sheet)
        assertTrue(c.previewError != null && c.preview == null && !c.ready)
        r.confirm()
        runCurrent()
        assertNull(r.ui.value.running)
        assertEquals(listOf("true"), bodies(calls).map { it["dry_run"]!!.jsonPrimitive.content })
        // The conversation alone needs no file list.
        assertTrue(RewindSheet.Confirm(c.point, RewindMode.Conversation, busy = true).ready)
    }

    @Test
    fun noAnswerToARealRewindIsNotAFailure() = runTest {
        val calls = mutableListOf<Call>()
        var points = 0
        val a = api(calls) { c ->
            if (c.path.endsWith("/rewind-points")) { points++; respond(Fixtures.rewindPointsJson, HttpStatusCode.OK, json) }
            else respond("""{"error":"the agent did not answer in time"}""", HttpStatusCode.GatewayTimeout, json)
        }
        val r = SessionRewind(sid, backgroundScope, { a }, null, StandardTestDispatcher(testScheduler))
        val composer = Composer("draft")
        r.composer = composer
        r.machine = "mini-1"
        r.open("0b1c0000-0000-4000-8000-000000000004")
        runCurrent()
        r.choose(RewindMode.Conversation)
        runCurrent()
        assertTrue(r.ui.value.uncertain)
        assertTrue(r.ui.value.error!!.startsWith("The rewind may still be running or done on mini-1; the conversation will show it."), r.ui.value.error)
        // The transcript catches up, the points are read again, and the composer is left alone.
        assertEquals(listOf<RewindOutcome?>(null), composer.outs)
        assertEquals(2, points)
        assertEquals("draft", composer.typed)
        r.dismissError()
        assertFalse(r.ui.value.uncertain)
    }

    @Test
    fun theQuietCheckIsReusedForAMinuteAndTryAgainKeepsTheTarget() = runTest {
        var points = 0
        var fail = true
        val a = api(mutableListOf()) { c ->
            if (c.path.endsWith("/rewind-points")) {
                points++
                if (fail) respond("""{"error":"bad gateway"}""", HttpStatusCode.BadGateway, json) else respond(Fixtures.rewindPointsJson, HttpStatusCode.OK, json)
            } else respond("{}", HttpStatusCode.NotFound, json)
        }
        var now = 0L
        val r = SessionRewind(sid, backgroundScope, { a }, null, StandardTestDispatcher(testScheduler), clock = { now })
        r.open("0b1c0000-0000-4000-8000-000000000004")
        runCurrent()
        assertEquals("0b1c0000-0000-4000-8000-000000000004", (r.ui.value.sheet as RewindSheet.Points).target)
        fail = false
        r.retry()
        runCurrent()
        assertIs<RewindSheet.Modes>(r.ui.value.sheet)
        r.dismiss()
        r.check()
        r.check()
        runCurrent()
        assertEquals(2, points)
        now += 61_000
        r.check()
        runCurrent()
        assertEquals(3, points)
    }

    @Test
    fun withTheScreenGoneThePromptWaitsInTheDraft() = runTest {
        val drafts = DraftStore(testDriver(), backgroundScope)
        val r = flow(mutableListOf(), drafts = drafts)
        r.open("0b1c0000-0000-4000-8000-000000000004")
        runCurrent()
        r.choose(RewindMode.Conversation)
        runCurrent()
        assertEquals("This screenshot shows the bug\nand the redirect loops", drafts.load(DraftKeys.session(sid)).text)

        // Typed into the draft while it ran: that text is kept, and the banner offers the prompt.
        val r2 = flow(mutableListOf(), drafts = drafts)
        drafts.update(DraftKeys.session(sid), dev.pooltime.core.drafts.Draft(""))
        r2.open("0b1c0000-0000-4000-8000-000000000004")
        runCurrent()
        r2.choose(RewindMode.Conversation)
        drafts.update(DraftKeys.session(sid), dev.pooltime.core.drafts.Draft("my new idea"))
        runCurrent()
        assertEquals("my new idea", drafts.load(DraftKeys.session(sid)).text)
        assertFalse(r2.ui.value.done!!.placed)
        r2.useRewoundPrompt()
        assertEquals("This screenshot shows the bug\nand the redirect loops", drafts.load(DraftKeys.session(sid)).text)
        assertTrue(r2.ui.value.done!!.placed)
    }

    @Test
    fun theSessionScreenPutsThePromptInTheComposer() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val engine = testEngine(testScheduler) { req ->
            when {
                req.url.encodedPath.endsWith("/rewind-points") -> respond(Fixtures.rewindPointsJson, HttpStatusCode.OK, json)
                req.url.encodedPath.endsWith("/rewind") -> respond(Fixtures.rewindOutcomeJson, HttpStatusCode.OK, json)
                else -> respond("{}", HttpStatusCode.NotFound, json)
            }
        }
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(store) { s, _, t -> FleetApi(engine, s, t) }
        val repo = SessionsRepository(conn, backgroundScope)
        val drafts = DraftStore(testDriver(), backgroundScope)
        val vm = SessionDetailViewModel(sid, repo, conn, drafts, compute = StandardTestDispatcher(testScheduler))
        vm.onComposer("an older draft", 14)
        vm.addImage("png", "AAAA")
        vm.openRewind("0b1c0000-0000-4000-8000-000000000003")
        runCurrent()
        vm.chooseRewind(RewindMode.Conversation)
        runCurrent()
        assertEquals("This screenshot shows the bug\nand the redirect loops", vm.ui.value.reply)
        assertTrue(vm.ui.value.images.isEmpty())
        assertEquals(vm.ui.value.reply.length, vm.ui.value.selStart)
        drafts.flush()
        assertEquals(vm.ui.value.reply, drafts.load(DraftKeys.session(sid)).text)
    }
}
