package dev.pooltime.core

import app.cash.sqldelight.db.SqlDriver
import dev.pooltime.core.net.ApiError
import dev.pooltime.core.outbox.Delivery
import dev.pooltime.core.outbox.OutMessage
import dev.pooltime.core.outbox.OutState
import dev.pooltime.core.outbox.Outbox
import dev.pooltime.core.outbox.Surroundings
import dev.pooltime.core.outbox.WaitsOn
import dev.pooltime.core.outbox.deliveryOf
import dev.pooltime.core.proto.CommandOutcome
import dev.pooltime.core.proto.CommandResult
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsState
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.Job
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue

/** A message that waits for a question: it never answers one by accident, and can always be sent. */
@OptIn(ExperimentalCoroutinesApi::class)
class HeldMessageTest {
    /** [dialog]: what the message is for; empty for one that must answer nothing, null where it says nothing. */
    private data class Sent(val text: String, val dialog: String?)

    private val free = FleetSession(sessionId = "s1", jobId = "j1", machine = "mini-1", state = SessionState.Working)
    private val asking = free.copy(state = SessionState.Blocked, status = SessionStatus.Waiting, needs = "answer: Which branch? (main / next)")

    /** Marked as waiting, with no question anybody could show. */
    private val marked = free.copy(state = SessionState.Blocked, dialogHook = "t9")

    private fun fleet(session: FleetSession, once: Boolean = true, link: Link = Link.Live): SessionsState {
        val caps = if (once) listOf("reply", "reply_once") else listOf("reply")
        return SessionsState(Snapshot(listOf(MachineInfo("mini-1", online = true, capabilities = caps)), listOf(session), caps), link)
    }

    private val state = MutableStateFlow(fleet(asking))
    private val sent = ArrayList<Sent>()
    private val ok = CommandOutcome("mini-1", CommandResult(ok = true))
    private var answer: suspend () -> CommandOutcome = { ok }
    private var ids = 0
    private val over = ApiError.Server(409, "the session has moved on", code = "moved_on")
    private val lost = ApiError.Server(504, "machine mini-1 did not answer in time")

    private fun TestScope.outbox(driver: SqlDriver = testDriver(), scope: CoroutineScope = backgroundScope) =
        Outbox(driver, state, scope, clock = { testScheduler.currentTime }, newId = { "m${++ids}" }) { m, _, _ ->
            sent += Sent(m.text, m.dialog)
            answer()
        }

    private fun Outbox.put(text: String, asked: Boolean = false, card: String? = null) =
        add(OutMessage(id(), "s1", "j1", text = text, createdAt = 0, asked = asked, card = card, dialog = card))

    private fun Outbox.one() = messages.value.single()

    private fun Outbox.says(session: FleetSession = state.value.snapshot!!.sessions.single()): Delivery {
        val once = "reply_once" in state.value.snapshot!!.serverCapabilities
        return deliveryOf(one(), Surroundings(session, null, state.value.link, question = false, open = null, reaches = false, now = 100_000, guards = once))
    }

    private fun TestScope.later(ms: Long = 120_000) {
        advanceTimeBy(ms)
        runCurrent()
    }

    @Test
    fun oneHeldForAQuestionGoesByItselfOnlyAsNoAnswer() = runTest {
        val box = outbox()
        box.put("Keep the old endpoint")
        later()
        assertEquals(emptyList(), sent)
        assertEquals(Delivery.Waiting(WaitsOn.Question("Which branch? (main / next)")), box.says())
        state.value = fleet(free)
        later()
        assertEquals(listOf(Sent("Keep the old endpoint", "")), sent)
    }

    /** #923: the session may have asked while its machine was away, and the list not say so yet. */
    @Test
    fun oneThatWaitedForAnAwayMachineAnswersNothing() = runTest {
        val here = fleet(free)
        val snap = here.snapshot!!
        state.value = here.copy(snapshot = snap.copy(machines = snap.machines.map { it.copy(online = false) }, sessions = emptyList(), offlineSessions = snap.sessions))
        val box = outbox()
        box.put("Hello")
        later()
        assertEquals(emptyList(), sent)
        state.value = here
        runCurrent()
        assertEquals(listOf(Sent("Hello", "")), sent)
    }

    /** The same for one the phone could not send: the session may have asked since. */
    @Test
    fun oneThatWaitedForThePhonesConnectionAnswersNothing() = runTest {
        state.value = fleet(free, link = Link.Reconnecting(null))
        val box = outbox()
        box.put("Hello")
        later()
        state.value = fleet(free)
        runCurrent()
        assertEquals(listOf(Sent("Hello", "")), sent)
    }

    @Test
    fun oneThatSurelyDidNotGoAnswersNothingWhenItIsTriedAgain() = runTest {
        state.value = fleet(free)
        answer = { throw ApiError.Server(429, "slow down") }
        val box = outbox()
        box.put("Hello")
        runCurrent()
        answer = { ok }
        later()
        assertEquals(listOf(Sent("Hello", null), Sent("Hello", "")), sent)
    }

    @Test
    fun oneThatWasNeverHeldSaysNothingOfADialog() = runTest {
        state.value = fleet(free)
        val box = outbox()
        box.put("Hello")
        later()
        assertEquals(listOf(Sent("Hello", null)), sent)
    }

    @Test
    fun withNoQuestionToShowItGoesByItselfAsNoAnswer() = runTest {
        state.value = fleet(marked)
        val box = outbox()
        box.put("Hello")
        later()
        assertEquals(listOf(Sent("Hello", "")), sent)
    }

    @Test
    fun refusedItStaysIsTriedAgainAndGoesOnceTheQuestionIsOver() = runTest {
        state.value = fleet(marked)
        answer = { throw over }
        val box = outbox()
        box.put("Hello")
        runCurrent()
        assertEquals(OutState.Waiting, box.one().state)
        assertEquals(Delivery.Waiting(WaitsOn.Question(refused = true)), box.says())
        // With growing pauses.
        later(600_000)
        assertTrue(sent.size in 4..16, "${sent.size}")
        assertTrue(sent.all { it.dialog == "" })
        answer = { ok }
        later()
        assertEquals(OutState.Taken, box.one().state)
    }

    @Test
    fun sendNowAsksTheMachineAndOnlyTheSecondButtonAnswers() = runTest {
        answer = { throw over }
        val box = outbox()
        box.put("Hello")
        runCurrent()
        box.press("m1", answer = false)
        runCurrent()
        assertEquals(listOf(Sent("Hello", "")), sent)
        assertEquals(Delivery.Waiting(WaitsOn.Question("Which branch? (main / next)", refused = true)), box.says())
        answer = { ok }
        box.press("m1", answer = true)
        runCurrent()
        assertEquals(Sent("Hello", null), sent.last())
        assertEquals(OutState.Taken, box.one().state)
    }

    @Test
    fun whileItsMachineChecksTheLineStays() = runTest {
        val gate = CompletableDeferred<CommandOutcome>()
        answer = { gate.await() }
        val box = outbox()
        box.put("Hello")
        runCurrent()
        box.press("m1", answer = false)
        runCurrent()
        assertEquals(Delivery.Waiting(WaitsOn.Question("Which branch? (main / next)", checking = true)), box.says())
    }

    /** What may have arrived is asked about again under its id, and never as an answer. */
    @Test
    fun anAnswerThatWasNotConfirmedIsNotRepeatedAsAnAnswer() = runTest {
        answer = { throw lost }
        val box = outbox()
        box.put("Hello")
        runCurrent()
        box.press("m1", answer = true)
        runCurrent()
        state.value = fleet(asking.copy(needs = "answer: Delete the branch? (yes / no)"))
        later()
        assertEquals(listOf(Sent("Hello", null)), sent)
        answer = { ok }
        state.value = fleet(free)
        later()
        // As it went: a machine looks for it on those terms only.
        assertEquals(listOf(Sent("Hello", null), Sent("Hello", null)), sent)
    }

    /** Said another way, the machine could miss that it has it, and deliver it twice. */
    @Test
    fun anUnconfirmedTryIsRepeatedAsItWent() = runTest {
        state.value = fleet(free)
        answer = { throw lost }
        val box = outbox()
        box.put("Hello")
        runCurrent()
        state.value = fleet(asking)
        later()
        assertEquals(listOf(Sent("Hello", null)), sent)
        // It can't go as no answer any more, so the button says what it does.
        assertEquals(Delivery.Waiting(WaitsOn.Question("Which branch? (main / next)", guarded = false), maybe = true), box.says())
        box.press("m1", answer = false)
        runCurrent()
        assertEquals(1, sent.size)
        answer = { ok }
        state.value = fleet(free)
        later()
        assertEquals(listOf(Sent("Hello", null), Sent("Hello", null)), sent)
    }

    @Test
    fun anAnswerThatSurelyWentNowhereLeavesItGuardable() = runTest {
        val box = outbox()
        box.put("Hello")
        runCurrent()
        answer = { throw lost }
        box.press("m1", answer = false)
        runCurrent()
        answer = { throw ApiError.Server(429, "slow down") }
        box.press("m1", answer = true)
        runCurrent()
        answer = { ok }
        state.value = fleet(free)
        later()
        assertEquals(Sent("Hello", ""), sent.last())
    }

    @Test
    fun nothingOvertakesOneThatMayHaveArrived() = runTest {
        state.value = fleet(free)
        answer = { throw lost }
        val box = outbox()
        box.put("One")
        runCurrent()
        answer = { ok }
        state.value = fleet(marked)
        box.put("Two")
        later()
        assertEquals(listOf(Sent("One", null)), sent)
        // Nor does "Send now" under the second.
        box.press("m2", answer = false)
        runCurrent()
        assertEquals(1, sent.size)
        state.value = fleet(free)
        later()
        assertEquals(listOf("One", "One", "Two"), sent.map { it.text })
    }

    @Test
    fun aRunStaysInOrderWhenATryFails() = runTest {
        val box = outbox()
        box.put("One")
        box.put("Two")
        runCurrent()
        answer = { throw ApiError.Server(429, "slow down") }
        box.press("m2", answer = false)
        runCurrent()
        assertEquals(listOf(Sent("One", "")), sent)
    }

    @Test
    fun whatStandsBehindARefusedOneAnswersNothingEither() = runTest {
        // Marked: One goes guarded, and a question the list doesn't show refuses it.
        state.value = fleet(marked)
        answer = { throw over }
        val box = outbox()
        box.put("One")
        runCurrent()
        state.value = fleet(free)
        box.put("Two")
        runCurrent()
        state.value = fleet(free)
        answer = { ok }
        later()
        assertEquals(Sent("Two", ""), sent.last())
    }

    @Test
    fun sendNowNeverAnswersOnAMachineThatWentBackAVersion() = runTest {
        val box = outbox()
        box.put("Hello")
        runCurrent()
        box.press("m1", answer = false)
        state.value = fleet(asking, once = false)
        later()
        assertEquals(emptyList(), sent)
    }

    @Test
    fun aButtonPressedForOneQuestionDoesNotAnswerAnother() = runTest {
        val box = outbox()
        box.put("Hello")
        runCurrent()
        state.value = fleet(asking, link = Link.Reconnecting(null))
        runCurrent()
        box.press("m1", answer = true)
        state.value = fleet(asking.copy(needs = "answer: Delete the branch? (yes / no)"))
        later()
        assertEquals(emptyList(), sent)
    }

    /** It can't say that it answers nothing, so nothing goes while a question is marked but by its owner's word. */
    @Test
    fun anOlderServerOrMachineGetsItOnlyByItsOwnersWordWhileItAsks() = runTest {
        state.value = fleet(marked, once = false)
        val box = outbox()
        box.put("Hello")
        later()
        assertEquals(emptyList(), sent)
        assertEquals(Delivery.Waiting(WaitsOn.Question(guarded = false)), box.says())
        box.press("m1", answer = true)
        runCurrent()
        assertEquals(listOf(Sent("Hello", null)), sent)
        assertEquals(OutState.Taken, box.one().state)
    }

    @Test
    fun anAnswerOnACardDoesNotWaitBehindARefusedMessage() = runTest {
        answer = { throw over }
        val box = outbox()
        box.put("Hello")
        runCurrent()
        box.press("m1", answer = false)
        runCurrent()
        answer = { ok }
        box.put("main", card = "t9")
        state.value = fleet(asking.copy(dialogHook = "t9"))
        runCurrent()
        assertEquals(Sent("main", "t9"), sent.last())
    }

    /** One line stands under a run of them: its button sends the run, in order, and only the first as the answer. */
    @Test
    fun theButtonSendsWhatStandsAboveItToo() = runTest {
        val box = outbox()
        box.put("One")
        box.put("Two")
        runCurrent()
        answer = {
            state.value = fleet(free)
            ok
        }
        box.press("m2", answer = true)
        later()
        assertEquals(listOf(Sent("One", null), Sent("Two", "")), sent)
    }

    @Test
    fun whatWasHeldStaysGuardedAfterTheAppWasClosed() = runTest {
        val driver = testDriver()
        val app = CoroutineScope(backgroundScope.coroutineContext + Job())
        outbox(driver, app).put("Hello")
        runCurrent()
        app.cancel()
        state.value = fleet(free, link = Link.Idle)
        val again = outbox(driver)
        state.value = fleet(free)
        runCurrent()
        assertEquals(listOf(Sent("Hello", "")), sent)
        assertEquals(OutState.Taken, again.one().state)
    }
}
