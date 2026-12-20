package dev.pooltime.core

import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.model.ModelApplies
import dev.pooltime.core.model.ModelControl
import dev.pooltime.core.model.ModelLabel
import dev.pooltime.core.model.ModelOp
import dev.pooltime.core.model.buttonLabel
import dev.pooltime.core.model.choiceLabel
import dev.pooltime.core.model.liveOp
import dev.pooltime.core.model.modelButtonDescription
import dev.pooltime.core.model.modelControl
import dev.pooltime.core.model.modelFamily
import dev.pooltime.core.model.modelLabel
import dev.pooltime.core.model.modelPill
import dev.pooltime.core.model.newSessionModelSupported
import dev.pooltime.core.model.withModelChange
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.CommandOutcome
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.ModelInfo
import dev.pooltime.core.proto.ModelChange
import dev.pooltime.core.fixtures.Fixtures
import dev.pooltime.core.proto.PendingModel
import dev.pooltime.core.proto.ProfileInfo
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.vm.SessionDetailViewModel
import io.ktor.client.engine.mock.MockEngine
import io.ktor.client.engine.mock.respond
import io.ktor.client.engine.mock.toByteArray
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpMethod
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Seeing and changing a session's model and effort: labels, the wire, the control's states. */
@OptIn(ExperimentalCoroutinesApi::class)
class ModelEffortTest {
    @AfterTest
    fun tearDown() = Dispatchers.resetMain()

    // --- labels

    @Test
    fun fullIdsAliasesAndRoutesAreNamedForPeople() {
        assertEquals("Opus 5.5", modelLabel("claude-opus-5-5"))
        assertEquals("Sonnet 5.5", modelLabel("claude-sonnet-5-5[1m]"))
        assertEquals("Fable 5.2", modelLabel("claude-fable-5-2"))
        assertEquals("Haiku 4.5", modelLabel("claude-haiku-4-5-20251001"))
        assertEquals("Opus 5", modelLabel("claude-opus-5"))
        assertEquals("Opus", modelLabel("opus"))
        assertEquals("Sonnet", modelLabel("sonnet[1m]"))
        assertEquals("Default", modelLabel("default"))
        assertEquals("gpt-6-sol", modelLabel("gpt-6-sol"))
        assertEquals("opusplan", modelLabel("opusplan"))
    }

    @Test
    fun familiesCompareIdsAndAliases() {
        assertEquals("opus", modelFamily("claude-opus-5-5"))
        assertEquals("opus", modelFamily("opus"))
        assertEquals("haiku", modelFamily("claude-haiku-4-5-20251001"))
        assertEquals("sonnet", modelFamily("claude-sonnet-5-5[1m]"))
        assertNull(modelFamily("default"))
        assertNull(modelFamily("gpt-6-sol"))
        assertNull(modelFamily(null))
    }

    @Test
    fun theButtonNamesTheModelAndOnlyASetEffort() {
        assertEquals(ModelLabel("Opus 5.5", "high"), buttonLabel(ModelInfo(model = "claude-opus-5-5", effort = "high", modelFlag = "opus", effortFlag = "high")))
        // Effort from the profile or the model: not on the button.
        assertEquals(ModelLabel("Opus 5.5"), buttonLabel(ModelInfo(model = "claude-opus-5-5", effort = "medium", modelFlag = "opus")))
        // Before the first answer: the flag's alias, else Default.
        assertEquals(ModelLabel("Opus"), buttonLabel(ModelInfo(modelFlag = "opus")))
        assertEquals(ModelLabel("Default"), buttonLabel(ModelInfo()))
        // A pool route as it is, even when the flag is an alias the pool maps.
        assertEquals(ModelLabel("gpt-6-sol"), buttonLabel(ModelInfo(model = "gpt-6-sol", modelFlag = "opus")))
        // A change applied since the last answer: the flag's family wins.
        assertEquals(ModelLabel("Sonnet", "low"), buttonLabel(ModelInfo(model = "claude-opus-5-5", modelFlag = "sonnet", effortFlag = "low")))
        assertEquals("Opus 5.5 · high", ModelLabel("Opus 5.5", "high").text)
    }

    @Test
    fun aChoiceIsLabelledAsItWillRun() {
        val info = ModelInfo(model = "claude-opus-5-5", effort = "high", modelFlag = "opus", effortFlag = "high")
        assertEquals(ModelLabel("Sonnet", "low"), choiceLabel(info, "sonnet", "low"))
        assertEquals(ModelLabel("Opus 5.5", "max"), choiceLabel(info, null, "max"))
        assertEquals(ModelLabel("Haiku", "high"), choiceLabel(info, "haiku", null))
        assertEquals(ModelLabel("Default"), choiceLabel(info, "default", "default"))
    }

    // --- the wire

    private val newAgentSnapshot = """
        {"machines":[{"name":"mini-a","online":true,"capabilities":["reply","session_model"],
          "profiles":[{"id":"default","label":"Personal","default":true,"default_model":"opus"},{"id":"claude-work","label":"Work","default_model":"sonnet"}]}],
         "server_capabilities":["move","session_model"],
         "sessions":[{"machine":"mini-a","session_id":"s1","name":"fix login","state":"working","profile":"default",
           "model_info":{"model":"claude-opus-5-5","effort":"high","model_flag":"opus","effort_flag":"high",
             "effort_fixed_by":"CLAUDE_CODE_EFFORT_LEVEL","pending":{"model":"sonnet","effort":"low","since":1766150000000,"error":"respawn failed"}}},
           {"machine":"mini-a","session_id":"s2","name":"bare","state":"done","model_info":{}}]}
    """.trimIndent()

    private val oldAgentSnapshot = """
        {"machines":[{"name":"mini-a","online":true,"capabilities":["reply"],"profiles":[{"id":"default","label":"Personal","default":true}]}],
         "sessions":[{"machine":"mini-a","session_id":"s1","name":"fix login","state":"done"}]}
    """.trimIndent()

    @Test
    fun newAgentsSendModelInfoAndProfileDefaults() {
        val snap = FleetJson.decodeFromString(Snapshot.serializer(), newAgentSnapshot)
        assertTrue(Capability.SESSION_MODEL in snap.machines[0].capabilities)
        assertTrue(ServerCapability.SESSION_MODEL in snap.serverCapabilities)
        assertEquals("opus", snap.machines[0].profiles[0].defaultModel)
        val info = snap.sessions[0].modelInfo!!
        assertEquals(
            ModelInfo("claude-opus-5-5", "high", "opus", "high", "CLAUDE_CODE_EFFORT_LEVEL", PendingModel("sonnet", "low", 1766150000000, "respawn failed")),
            info,
        )
        // Every field optional.
        assertEquals(ModelInfo(), snap.sessions[1].modelInfo)
    }

    @Test
    fun olderAgentsAndServersDecodeWithoutIt() {
        val snap = FleetJson.decodeFromString(Snapshot.serializer(), oldAgentSnapshot)
        assertNull(snap.sessions[0].modelInfo)
        assertNull(snap.machines[0].profiles[0].defaultModel)
        assertEquals(ModelControl.Hidden, modelControl(snap.sessions[0], snap.machines[0], snap, null, live = true))
    }

    @Test
    fun aModelChangesAnswerSaysWhenItApplies() {
        val out = FleetJson.decodeFromString(CommandOutcome.serializer(), """{"machine":"mini-a","result":{"ok":true,"model_change":"after_turn"}}""")
        assertEquals("after_turn", out.result.modelChange)
    }

    @Test
    fun theServersOwnFixturesDecode() {
        val snap = FleetJson.decodeFromString(Snapshot.serializer(), Fixtures.snapshotJson)
        val mini1 = snap.machines.first { it.name == "mini-1" }
        assertTrue(Capability.SESSION_MODEL in mini1.capabilities)
        assertEquals("opus", mini1.profiles.first { it.id == "claude-personal" }.defaultModel)
        assertNull(mini1.profiles.first { it.id == "claude-work" }.defaultModel)
        val withInfo = snap.sessions.filter { it.modelInfo != null }.associateBy { it.state }
        val working = withInfo.getValue(SessionState.Working).modelInfo!!
        assertEquals(ModelLabel("Sonnet 5.5", "high"), buttonLabel(working))
        val blocked = withInfo.getValue(SessionState.Blocked).modelInfo!!
        assertEquals(PendingModel("haiku", "low", blocked.pending!!.since), blocked.pending)
        assertEquals(ModelLabel("Opus 5.5"), buttonLabel(blocked))
        val done = withInfo.getValue(SessionState.Done).modelInfo!!
        assertEquals("CLAUDE_CODE_EFFORT_LEVEL", done.effortFixedBy)
        // Sonnet on a profile whose default is Opus: the list shows it.
        assertEquals("Sonnet 5.5", modelPill(withInfo.getValue(SessionState.Working), snap))
        // Older agents' rows (mini-2) carry none.
        assertTrue(snap.sessions.filter { it.machine == "mini-2" }.all { it.modelInfo == null })

        val out = FleetJson.decodeFromString(CommandOutcome.serializer(), Fixtures.modelOutcomeJson)
        assertEquals(ModelChange.AFTER_TURN, out.result.modelChange)
        assertTrue(out.result.ok)
    }

    private val jsonHeaders = headersOf(HttpHeaders.ContentType, "application/json")

    @Test
    fun setModelPostsBothFieldsWithNullForKeep() = runTest {
        val bodies = mutableListOf<Pair<String, String>>()
        val api = FleetApi(
            MockEngine { req ->
                bodies += req.url.encodedPath to req.body.toByteArray().decodeToString()
                respond("""{"machine":"mini-a","result":{"ok":true,"model_change":"applied"}}""", HttpStatusCode.OK, jsonHeaders)
            },
            "https://fleet.example.lan:3470/",
            "ptf_test",
        )
        assertEquals("applied", api.setModel("s 1", "sonnet", null).result.modelChange)
        val (path, body) = bodies.single()
        assertEquals("/fleet/v1/sessions/s%201/model", path)
        val o = Json.parseToJsonElement(body).jsonObject
        assertEquals("sonnet", o["model"]!!.jsonPrimitive.content)
        assertEquals(JsonNull, o["effort"])

        api.dispatch("example/app", "fix it", "fix it", model = "haiku", effort = "max")
        val d = Json.parseToJsonElement(bodies.last().second).jsonObject
        assertEquals("haiku", d["model"]!!.jsonPrimitive.content)
        assertEquals("max", d["effort"]!!.jsonPrimitive.content)
        // Left out when not picked: older servers never see them.
        api.dispatch("example/app", "fix it", "fix it")
        val plain = Json.parseToJsonElement(bodies.last().second).jsonObject
        assertTrue("model" !in plain && "effort" !in plain)
    }

    // --- the control

    private val machine = MachineInfo(name = "mini-a", online = true, capabilities = listOf(Capability.REPLY, Capability.SESSION_MODEL))
    private val info = ModelInfo(model = "claude-opus-5-5", effort = "high", modelFlag = "opus", effortFlag = "high")
    private val row = FleetSession(machine = "mini-a", sessionId = "s1", name = "fix login", state = SessionState.Done, modelInfo = info)
    private fun snap(vararg sessions: FleetSession, server: List<String> = listOf(ServerCapability.SESSION_MODEL), m: MachineInfo = machine) =
        Snapshot(machines = listOf(m), sessions = sessions.toList(), serverCapabilities = server)

    @Test
    fun hiddenUnlessBothEndsSupportItAndTheRowHasModelInfo() {
        assertIs<ModelControl.Idle>(modelControl(row, machine, snap(row), null, live = true))
        assertEquals(ModelControl.Hidden, modelControl(row, machine, snap(row, server = emptyList()), null, live = true))
        val oldAgent = machine.copy(capabilities = listOf(Capability.REPLY))
        assertEquals(ModelControl.Hidden, modelControl(row, oldAgent, snap(row, m = oldAgent), null, live = true))
        assertEquals(ModelControl.Hidden, modelControl(row.copy(modelInfo = null), machine, snap(row), null, live = true))
    }

    @Test
    fun idleReadsTheRowAndIsOffWhileTheMachineIs() {
        val c = modelControl(row, machine, snap(row), null, live = true) as ModelControl.Idle
        assertEquals(ModelLabel("Opus 5.5", "high"), c.now.label)
        assertEquals("opus", c.now.family)
        assertEquals("high", c.now.effort)
        assertEquals(ModelApplies.Now, c.now.applies)
        assertTrue(c.enabled)
        assertEquals("Model Opus 5.5, effort high. Change", modelButtonDescription(c))
        val offline = machine.copy(online = false)
        assertEquals(false, (modelControl(row, offline, snap(row, m = offline), null, live = true) as ModelControl.Shown).enabled)
        assertEquals(false, (modelControl(row, machine, snap(row), null, live = false) as ModelControl.Shown).enabled)
        // When it applies follows the state.
        assertEquals(ModelApplies.AfterTurn, (modelControl(row.copy(state = SessionState.Working), machine, snap(row), null, true) as ModelControl.Shown).now.applies)
        assertEquals(ModelApplies.NextMessage, (modelControl(row.copy(state = SessionState.Stopped), machine, snap(row), null, true) as ModelControl.Shown).now.applies)
        // No effort flag: the effort is the profile's, the last answer's when known.
        val fromProfile = modelControl(row.copy(modelInfo = ModelInfo(model = "claude-opus-5-5", effort = "medium")), machine, snap(row), null, true) as ModelControl.Shown
        assertTrue(fromProfile.now.effortFromProfile)
        assertEquals("medium", fromProfile.now.effort)
    }

    @Test
    fun sendingThenWaitingForTheTurnThenFailed() {
        val sending = modelControl(row, machine, snap(row), ModelOp.Sending("sonnet", "low"), live = true) as ModelControl.Pending
        assertTrue(sending.sending)
        assertEquals(false, sending.enabled)
        assertEquals(ModelLabel("Sonnet", "low"), sending.to)
        assertEquals("Switching to Sonnet · low", modelButtonDescription(sending))

        val waiting = row.copy(state = SessionState.Working, modelInfo = info.copy(pending = PendingModel("sonnet", null, 1)))
        val w = modelControl(waiting, machine, snap(waiting), null, live = true) as ModelControl.Pending
        assertEquals(false, w.sending)
        assertEquals(ModelLabel("Sonnet", "high"), w.to)

        val failedThere = waiting.copy(modelInfo = waiting.modelInfo!!.copy(pending = PendingModel("sonnet", null, 1, "respawn failed")))
        val f = modelControl(failedThere, machine, snap(failedThere), null, live = true) as ModelControl.Failed
        assertEquals("respawn failed", f.error)
        assertEquals(ModelLabel("Opus 5.5", "high"), f.now.label, "the button shows what it still runs on")
        assertEquals("Model change failed. Still Opus 5.5", modelButtonDescription(f))

        val failedHere = modelControl(row, machine, snap(row), ModelOp.Failed("haiku", null, "mini-a: no", "opus", "high"), live = true) as ModelControl.Failed
        assertEquals(ModelLabel("Haiku", "high"), failedHere.to)
        assertEquals("mini-a: no", failedHere.error)
    }

    @Test
    fun aFailureHereGoesOnceTheFlagsChangeElsewhere() {
        val op = ModelOp.Failed("haiku", null, "no", "opus", "high")
        assertEquals(op, liveOp(op, info))
        assertNull(liveOp(op, info.copy(modelFlag = "sonnet")))
        val sending = ModelOp.Sending("haiku", null)
        assertEquals(sending, liveOp(sending, info.copy(modelFlag = "sonnet")))
    }

    @Test
    fun aChangeShowsAsTheAgentWillApplyIt() {
        // Idle or stopped: the flags change ("default" removes one).
        assertEquals(info.copy(modelFlag = "sonnet", effortFlag = null), row.withModelChange("sonnet", "default", 5).modelInfo)
        assertEquals(info.copy(effortFlag = "low"), row.copy(state = SessionState.Stopped).withModelChange(null, "low", 5).modelInfo)
        // Mid-turn: pending.
        assertEquals(info.copy(pending = PendingModel("sonnet", null, 5)), row.copy(state = SessionState.Working).withModelChange("sonnet", null, 5).modelInfo)
        // No model info: left alone.
        val bare = row.copy(modelInfo = null)
        assertEquals(bare, bare.withModelChange("sonnet", null, 5))
    }

    @Test
    fun theListPillShowsOnlyAModelOffItsProfilesDefault() {
        val snap = FleetJson.decodeFromString(Snapshot.serializer(), newAgentSnapshot)
        val s1 = snap.sessions[0]
        // Opus on an Opus profile: no pill.
        assertNull(modelPill(s1, snap))
        // Opus on a Sonnet profile.
        assertEquals("Opus 5.5", modelPill(s1.copy(profile = "claude-work"), snap))
        // No profile named: the machine's default profile.
        assertEquals("Haiku 4.5", modelPill(s1.copy(profile = null, modelInfo = ModelInfo(model = "claude-haiku-4-5-20251001")), snap))
        // A pool route or an unknown profile default: no pill.
        assertNull(modelPill(s1.copy(modelInfo = ModelInfo(model = "gpt-6-sol")), snap))
        assertNull(modelPill(s1.copy(profile = "other"), snap))
        assertNull(modelPill(s1.copy(modelInfo = null), snap))
    }

    @Test
    fun newSessionPickersNeedTheServerAndACapableMachine() {
        val snap = FleetJson.decodeFromString(Snapshot.serializer(), newAgentSnapshot)
        assertTrue(newSessionModelSupported(snap, null))
        assertTrue(newSessionModelSupported(snap, "mini-a"))
        assertTrue(!newSessionModelSupported(snap, "mini-b"))
        assertTrue(!newSessionModelSupported(snap.copy(serverCapabilities = emptyList()), null))
        val old = FleetJson.decodeFromString(Snapshot.serializer(), oldAgentSnapshot).copy(serverCapabilities = listOf(ServerCapability.SESSION_MODEL))
        assertTrue(!newSessionModelSupported(old, null))
    }

    // --- the view model

    private val creds = Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")

    @Test
    fun changeModelSpinsThenSaysWhenItApplies() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val answer = CompletableDeferred<String>()
        val sent = mutableListOf<String>()
        val engine = testEngine(testScheduler) { req ->
            val path = req.url.encodedPath
            when {
                path.endsWith("/events") -> awaitCancellation()
                path.endsWith("/transcript") -> awaitCancellation()
                req.method == HttpMethod.Get && path.endsWith("/sessions") ->
                    respond(FleetJson.encodeToString(Snapshot.serializer(), snap(row)), HttpStatusCode.OK, jsonHeaders)
                else -> {
                    sent += path + " " + req.body.toByteArray().decodeToString()
                    respond(answer.await(), HttpStatusCode.OK, jsonHeaders)
                }
            }
        }
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(store) { s, _, t -> FleetApi(engine, s, t) }
        val repo = SessionsRepository(conn, backgroundScope)
        val vm = SessionDetailViewModel("s1", repo, conn, DraftStore(testDriver(), backgroundScope), compute = StandardTestDispatcher(testScheduler))
        val messages = mutableListOf<String>()
        backgroundScope.launch { vm.messages.collect { messages += it } }
        repo.refresh()
        advanceUntilIdle()
        assertIs<ModelControl.Idle>(vm.ui.value.model)

        vm.changeModel("sonnet", "low")
        // A double tap, before `ui` has caught up with the first: still one request.
        vm.changeModel("sonnet", "low")
        // Not advanceUntilIdle: virtual time would run the call into its timeout.
        runCurrent()
        val pending = vm.ui.value.model as ModelControl.Pending
        assertTrue(pending.sending)
        assertEquals(ModelLabel("Sonnet", "low"), pending.to)
        // A second tap while it goes sends nothing more.
        vm.changeModel("haiku", null)
        answer.complete("""{"machine":"mini-a","result":{"ok":true,"model_change":"applied"}}""")
        advanceUntilIdle()
        assertEquals(listOf("""/fleet/v1/sessions/s1/model {"model":"sonnet","effort":"low"}"""), sent)
        assertEquals(listOf("Now on Sonnet · low"), messages)
        // Shown as applied until the agent reports.
        val idle = vm.ui.value.model as ModelControl.Idle
        assertEquals(ModelLabel("Sonnet", "low"), idle.now.label)
    }

    @Test
    fun aRefusedChangeShowsOnTheButtonUntilTriedAgain() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val answers = ArrayDeque(
            listOf(
                """{"machine":"mini-a","result":{"ok":false,"error":"claude respawn failed"}}""",
                """{"machine":"mini-a","result":{"ok":true,"model_change":"next_start"}}""",
            ),
        )
        val engine = testEngine(testScheduler) { req ->
            val path = req.url.encodedPath
            when {
                path.endsWith("/events") -> awaitCancellation()
                path.endsWith("/transcript") -> awaitCancellation()
                req.method == HttpMethod.Get && path.endsWith("/sessions") ->
                    respond(FleetJson.encodeToString(Snapshot.serializer(), snap(row)), HttpStatusCode.OK, jsonHeaders)
                else -> respond(answers.removeFirst(), HttpStatusCode.OK, jsonHeaders)
            }
        }
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(store) { s, _, t -> FleetApi(engine, s, t) }
        val repo = SessionsRepository(conn, backgroundScope)
        val vm = SessionDetailViewModel("s1", repo, conn, DraftStore(testDriver(), backgroundScope), compute = StandardTestDispatcher(testScheduler))
        val messages = mutableListOf<String>()
        backgroundScope.launch { vm.messages.collect { messages += it } }
        repo.refresh()
        advanceUntilIdle()

        vm.changeModel("sonnet", null)
        advanceUntilIdle()
        val failed = vm.ui.value.model as ModelControl.Failed
        assertEquals("mini-a: claude respawn failed", failed.error)
        assertEquals(ModelLabel("Opus 5.5", "high"), failed.now.label, "the optimistic change was dropped")
        assertEquals(listOf("Couldn't switch to Sonnet · high"), messages)

        vm.changeModel("sonnet", null)
        advanceUntilIdle()
        assertIs<ModelControl.Idle>(vm.ui.value.model)
        assertEquals("Applies with your next message", messages.last())
    }
}
