package dev.pooltime.core

import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.lists.GivenStep
import dev.pooltime.core.needs.DONE
import dev.pooltime.core.needs.Need
import dev.pooltime.core.needs.NeedAnswers
import dev.pooltime.core.needs.NeedRead
import dev.pooltime.core.needs.YES
import dev.pooltime.core.needs.keyOf
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.outbox.DialogAnswer
import dev.pooltime.core.outbox.ShownOption
import dev.pooltime.core.outbox.ShownQuestion
import dev.pooltime.core.proto.Activity
import dev.pooltime.core.proto.ActivityKind
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.NeedsYou
import dev.pooltime.core.proto.OpenPlan
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsState
import io.ktor.client.engine.mock.respond
import io.ktor.client.engine.mock.toByteArray
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue

/** An answer goes to just what its owner was shown, or nowhere. */
class NeedAnswersTest {
    private val base = FleetSession(
        machine = "mini", sessionId = "s1", jobId = "j1", name = "cart cards", state = SessionState.Blocked, status = SessionStatus.Idle,
        activity = Activity(ActivityKind.Active), needs = "Which card?", profile = "claude",
    )
    private val all = listOf(Capability.PEEK_WROTE, Capability.REPLY_ONCE, Capability.REPLY_AFTER, Capability.REPLY_AS_SHOWN)

    private class Fleet(val scope: TestScope, session: FleetSession, all: List<String>, val drafts: DraftStore = DraftStore(testDriver(), scope.backgroundScope)) {
        /** The last message the machine has now. */
        var last = "m1"
        var status = HttpStatusCode.OK
        var peeks = HttpStatusCode.OK
        var typedThere: Long? = null
        val sent = mutableListOf<Pair<String, JsonObject>>()
        val state = MutableStateFlow(
            SessionsState(
                Snapshot(
                    machines = listOf(MachineInfo(name = "mini", online = true, capabilities = all + Capability.SHOWN_ANSWERS)), sessions = listOf(session),
                    serverCapabilities = all,
                ),
                Link.Live,
            ),
        )
        private val engine = testEngine(scope.testScheduler) { req ->
            val path = req.url.encodedPath.removePrefix("/fleet/v1/sessions/")
            val headers = headersOf("Content-Type", "application/json")
            if (path.endsWith("/peek")) return@testEngine respond("""{"result":{"ok":true,"peek":{"last":{"id":"$last","text":"Which card?"},"last_user_at":$typedThere}}}""", peeks, headers)
            sent += path to FleetJson.parseToJsonElement(req.body.toByteArray().decodeToString().ifEmpty { "{}" }).jsonObject
            if (status != HttpStatusCode.OK) respond("""{"error":"no"}""", status, headers) else respond("""{"result":{"ok":true}}""", headers = headers)
        }
        val api = FleetApi(engine, "https://fleet.example.lan:3470", "ptf_t")
        val answers = NeedAnswers(state, drafts, scope.backgroundScope, { scope.testScheduler.currentTime }) { api }

        fun session(f: (FleetSession) -> FleetSession) {
            val snap = state.value.snapshot!!
            state.value = state.value.copy(snapshot = snap.copy(sessions = snap.sessions.map(f)))
        }

        fun held() = scope.run {
            advanceTimeBy(NeedAnswers.HOLD_MS + 1)
            runCurrent()
        }

        fun body(i: Int = 0) = sent[i].second
        fun JsonObject.text() = getValue("text").jsonPrimitive.content
    }

    private fun text(line: String? = "Which card?", last: String? = "m1") = NeedRead(Need.Text, "Which card?", options = listOf("red"), last = last, line = line, about = "Which card?")

    @Test
    fun aQuestionInTextIsAnsweredForThatMessageAlone() = runTest {
        val f = Fleet(this, base, all)
        assertTrue(f.answers.give(base, "shop", text(), picked = "red"))
        runCurrent()
        // It can still be taken back.
        assertTrue(f.sent.isEmpty())
        f.held()
        assertEquals("s1/reply", f.sent.single().first)
        assertEquals("""{"id":"m1","line":"Which card?"}""", f.body()["after"].toString())
        assertEquals("You asked: “Which card?”\n\nred", f.body().getValue("text").jsonPrimitive.content)
        assertEquals(GivenStep.There, f.answers.state.value.single().step)
    }

    @Test
    fun takenBackNothingGoes() = runTest {
        val f = Fleet(this, base, all)
        f.answers.give(base, "shop", text(), picked = "red")
        assertEquals("red", f.answers.undo()?.label)
        f.held()
        assertTrue(f.sent.isEmpty())
    }

    /** Where the machine can't hold it against the message, the message is read again right before. */
    @Test
    fun aNewerMessageTakesNoAnswer() = runTest {
        val f = Fleet(this, base, all)
        f.answers.give(base, "shop", text(line = null), words = "the red one")
        f.last = "m2"
        f.held()
        assertTrue(f.sent.isEmpty())
        val a = f.answers.state.value.single()
        assertEquals(GivenStep.Failed to "its session went on meanwhile", a.step to a.why)
    }

    @Test
    fun withTheSameLastMessageItGoesAsAMessageAndIntoNoDialog() = runTest {
        val f = Fleet(this, base, all)
        f.answers.give(base, "shop", text(line = null), words = "the red one")
        f.held()
        assertEquals("You asked: “Which card?”\n\nthe red one", f.body().getValue("text").jsonPrimitive.content)
        assertEquals("\"\"", f.body()["dialog"].toString())
    }

    @Test
    fun anotherWaitTakesNothing() = runTest {
        val flag = base.copy(needsYou = NeedsYou("Look", since = 50))
        val plan = base.copy(plan = OpenPlan("p1", "1. Draw"))
        val dialog = base.copy(dialog = "d1")
        val cases = listOf<Triple<FleetSession, NeedRead, (FleetSession) -> FleetSession>>(
            Triple(flag, NeedRead(Need.Flag(50), "Needs you: Look", options = listOf(DONE), about = "Look")) { s -> s.copy(needsYou = NeedsYou("Look", since = 51)) },
            Triple(plan, NeedRead(Need.Plan("p1"), "Go?", options = listOf(YES))) { s -> s.copy(plan = OpenPlan("p2", "1. Delete")) },
            Triple(dialog, NeedRead(Need.Dialog("d1"), "Ship?")) { s -> s.copy(dialog = "d2") },
            Triple(base, text()) { s -> s.copy(dialog = "d2") },
        )
        for ((session, read, moveOn) in cases) {
            val f = Fleet(this, session, all)
            // A dialog's answer goes at once: its session has moved on when the press comes.
            if (read.need is Need.Dialog) {
                f.session(moveOn)
                assertTrue(f.answers.giveDialog(session, "shop", read, "Yes", listOf(DialogAnswer("Ship?", listOf("Yes")))))
                runCurrent()
            } else {
                assertTrue(f.answers.give(session, "shop", read, picked = read.options.first()))
                f.session(moveOn)
                f.held()
            }
            assertTrue(f.sent.isEmpty(), "${read.need}")
            assertEquals(GivenStep.Failed, f.answers.state.value.single().step, "${read.need}")
        }
    }

    @Test
    fun doneTellsTheSessionThenTakesTheFlagDown() = runTest {
        val s = base.copy(needsYou = NeedsYou("Plug in the phone", since = 50))
        val f = Fleet(this, s, all)
        f.answers.give(s, "shop", NeedRead(Need.Flag(50), "t", options = listOf(DONE), about = "Plug in the phone"), picked = DONE)
        f.held()
        assertEquals(listOf("s1/reply", "s1/needs-you"), f.sent.map { it.first })
        assertEquals("You asked: “Plug in the phone”\n\nDone", f.body().getValue("text").jsonPrimitive.content)
        assertEquals("50", f.body(1)["since"].toString())
    }

    @Test
    fun wordsUnderAFlagLeaveItUp() = runTest {
        val s = base.copy(needsYou = NeedsYou("Plug in the phone", since = 50))
        val f = Fleet(this, s, all)
        f.answers.give(s, "shop", NeedRead(Need.Flag(50), "t", options = listOf(DONE), about = "Plug in the phone"), words = "Tonight")
        f.held()
        assertEquals(listOf("s1/reply"), f.sent.map { it.first })
    }

    /** Words under a no never approve a plan. */
    @Test
    fun aPlanGetsItsYesOrWhatIsToBeDifferent() = runTest {
        val s = base.copy(plan = OpenPlan("p1", "1. Draw"))
        for ((picked, words, said) in listOf(Triple(YES, null, "Yes, go ahead with the plan."), Triple(null, "yes", "No, keep planning: yes"))) {
            val f = Fleet(this, s, all)
            f.answers.give(s, "shop", NeedRead(Need.Plan("p1"), "Go?", options = listOf(YES)), picked, words)
            f.held()
            assertEquals(said to "\"p1\"", f.body().getValue("text").jsonPrimitive.content to f.body()["dialog"].toString())
        }
    }

    @Test
    fun aDialogsAnswerCarriesWhatWasShown() = runTest {
        val s = base.copy(dialog = "d1")
        val f = Fleet(this, s, all)
        val read = NeedRead(Need.Dialog("d1"), "Ship?", shown = listOf(ShownQuestion("Ship?", listOf(ShownOption("Yes")))))
        assertTrue(f.answers.giveDialog(s, "shop", read, "Yes", listOf(DialogAnswer("Ship?", listOf("Yes")))))
        runCurrent()
        assertEquals("\"d1\"", f.body()["dialog"].toString())
        assertTrue("Ship?" in f.body()["shown"].toString() && "Ship?" in f.body()["answers"].toString())
    }

    /** Nobody knows whether the first try arrived: the same answer under the same id, never a second one. */
    @Test
    fun aDoubtfulTryGoesAgainUnderItsId() = runTest {
        val f = Fleet(this, base, all)
        f.status = HttpStatusCode.InternalServerError
        f.answers.give(base, "shop", text(), picked = "red")
        f.held()
        f.status = HttpStatusCode.OK
        advanceTimeBy(5_000)
        runCurrent()
        assertTrue(f.sent.size >= 2)
        assertEquals(1, f.sent.map { it.second["send_id"].toString() }.distinct().size)
        assertTrue(f.sent.last().second["tried_ms_ago"] != null)
        assertEquals(GivenStep.There, f.answers.state.value.single().step)
    }

    @Test
    fun aRefusedOneSaysWhyAndIsNotSentAgain() = runTest {
        val f = Fleet(this, base, all)
        f.status = HttpStatusCode.BadRequest
        f.answers.give(base, "shop", text(), picked = "red")
        f.held()
        advanceTimeBy(60_000)
        runCurrent()
        assertEquals(1, f.sent.size)
        assertEquals(GivenStep.Failed, f.answers.state.value.single().step)
    }

    /** The read before a send says nothing of the session where it fails: it is tried again, as never sent. */
    @Test
    fun aReadThatFailsIsTriedAgain() = runTest {
        val f = Fleet(this, base, all)
        f.peeks = HttpStatusCode.InternalServerError
        f.answers.give(base, "shop", text(line = null), words = "red")
        f.held()
        assertTrue(f.sent.isEmpty())
        assertEquals(GivenStep.Going to null, f.answers.state.value.single().let { it.step to it.tried })
        f.peeks = HttpStatusCode.OK
        advanceTimeBy(5_000)
        runCurrent()
        assertEquals(GivenStep.There, f.answers.state.value.single().step)
    }

    /** They typed to it in the session meanwhile: that was the answer. */
    @Test
    fun whatWasTypedInTheSessionTakesNoAnswerAfterIt() = runTest {
        val f = Fleet(this, base, all)
        f.answers.give(base, "shop", text(line = null), words = "the red one")
        f.typedThere = 99
        f.held()
        assertTrue(f.sent.isEmpty())
        assertEquals(GivenStep.Failed, f.answers.state.value.single().step)
    }

    @Test
    fun aNewAnswerTakesTheRefusedOnesPlace() = runTest {
        val f = Fleet(this, base, all)
        f.last = "m2"
        f.answers.give(base, "shop", text(line = null), words = "red")
        f.held()
        f.answers.give(base, "shop", text(line = null, last = "m2"), words = "red")
        assertEquals(GivenStep.Holding, f.answers.state.value.single().step)
    }

    /** What the session still waits with a while later counts again, with no page open. */
    @Test
    fun aDeliveredOneIsForgottenAWhileLater() = runTest {
        val f = Fleet(this, base, all)
        f.answers.give(base, "shop", text(), picked = "red")
        f.held()
        advanceTimeBy(NeedAnswers.ASKS_AGAIN_MS + 1)
        runCurrent()
        assertTrue(f.answers.state.value.isEmpty())
    }

    /** The first try may have arrived, and is what the session heard since: the same answer goes again. */
    @Test
    fun whatItHeardAfterADoubtfulTryDoesNotRefuseIt() = runTest {
        val f = Fleet(this, base, all)
        f.status = HttpStatusCode.InternalServerError
        f.answers.give(base, "shop", text(line = null), words = "red")
        f.held()
        f.typedThere = 99
        f.status = HttpStatusCode.OK
        advanceTimeBy(5_000)
        runCurrent()
        assertEquals(GivenStep.There, f.answers.state.value.single().step)
        assertEquals(1, f.sent.map { it.second["send_id"].toString() }.distinct().size)
    }

    @Test
    fun whatIsOnItsWayOutlivesTheApp() = runTest {
        val drafts = DraftStore(testDriver(), backgroundScope)
        val f = Fleet(this, base, all, drafts)
        f.answers.give(base, "shop", text(), picked = "red")
        runCurrent()
        val again = Fleet(this, base, all, drafts)
        runCurrent()
        assertEquals("s1/reply", again.sent.single().first)
        assertEquals(keyOf(base, Need.Text, "m1"), again.answers.state.value.single().key)
    }
}
