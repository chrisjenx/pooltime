package dev.pooltime.core

import app.cash.sqldelight.db.SqlDriver
import dev.pooltime.core.net.ApiError
import dev.pooltime.core.outbox.Delivery
import dev.pooltime.core.outbox.HeldBy
import dev.pooltime.core.outbox.KeptNote
import dev.pooltime.core.outbox.OutMessage
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.outbox.ShownQuestion
import dev.pooltime.core.outbox.DialogAnswer
import dev.pooltime.core.outbox.BoardRef
import dev.pooltime.core.outbox.OutState
import dev.pooltime.core.outbox.Outbox
import dev.pooltime.core.outbox.Surroundings
import dev.pooltime.core.outbox.answerTooLate
import dev.pooltime.core.outbox.deliveryOf
import dev.pooltime.core.outbox.keptNotes
import dev.pooltime.core.proto.CommandOutcome
import dev.pooltime.core.proto.CommandResult
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.PastedImage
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
import kotlin.test.assertNotEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** A message stays on the device until its session has it, goes again by itself, and never twice. */
@OptIn(ExperimentalCoroutinesApi::class)
class OutboxTest {
    private data class Sent(val id: String, val session: String, val text: String, val images: Int, val ago: Long?)

    private val s1 = FleetSession(sessionId = "s1", jobId = "j1", machine = "mini-1")

    private fun fleet(once: Boolean = true, sessions: List<FleetSession> = listOf(s1), offline: List<FleetSession> = emptyList(), link: Link = Link.Live): SessionsState {
        val caps = if (once) listOf("reply", "reply_once") else listOf("reply")
        return SessionsState(Snapshot(listOf(MachineInfo("mini-1", online = offline.isEmpty(), capabilities = caps)), sessions, caps, offline), link)
    }

    private val state = MutableStateFlow(fleet())
    private val sent = ArrayList<Sent>()
    private var answer: suspend () -> CommandOutcome = { ok }
    private val ok = CommandOutcome("mini-1", CommandResult(ok = true))
    private var ids = 0

    private fun TestScope.outbox(driver: SqlDriver = testDriver(), scope: CoroutineScope = backgroundScope) =
        Outbox(driver, state, scope, clock = { testScheduler.currentTime }, newId = { "m${++ids}" }) { m, images, ago ->
            sent += Sent(m.id, m.session, m.text, images.size, ago)
            answer()
        }

    private fun Outbox.put(text: String, images: List<PastedImage> = emptyList()) = add(OutMessage(id(), "s1", "j1", text = text, createdAt = 0), images)
    private val Outbox.states get() = messages.value.map { it.state }

    private val timeout = ApiError.Server(504, "machine mini-1 did not answer in time")
    private val offlineError = ApiError.Server(404, "machine mini-1 is offline (or still reconnecting)")

    @Test
    fun aMessageStaysUntilTheConversationShowsIt() = runTest {
        val box = outbox()
        box.put("Hello", listOf(PastedImage(1, "jpg", "AAAA")))
        // Kept before anything is sent.
        assertEquals(listOf(OutState.Waiting), box.states)
        assertEquals(0, sent.size)
        runCurrent()
        assertEquals(listOf(Sent("m1", "s1", "Hello", 1, null)), sent)
        assertEquals(listOf(OutState.Taken), box.states)
        // However long that takes.
        advanceTimeBy(24 * 3_600_000)
        assertEquals(listOf(OutState.Taken), box.states)
        assertEquals(1, sent.size)
        box.arrived("s1", mapOf("m1" to "u1"))
        assertEquals(emptyList(), box.states)
        assertEquals(emptyList(), box.imagesOf("m1"))
    }

    @Test
    fun aFailedOneGoesAgainByItselfUnderTheSameId() = runTest {
        val box = outbox()
        answer = { throw timeout }
        box.put("Hello")
        runCurrent()
        assertEquals(OutState.Waiting, box.messages.value.single().state)
        assertEquals("machine mini-1 did not answer in time", box.messages.value.single().why)
        answer = { ok }
        advanceTimeBy(1_500)
        runCurrent()
        assertEquals(listOf("m1", "m1"), sent.map { it.id })
        // It may have arrived the first time: the machine is told since when to look.
        assertEquals(listOf(null, 1_000L), sent.map { it.ago })
        assertEquals(listOf(OutState.Taken), box.states)
    }

    @Test
    fun whereNothingMakesSureOfOnceItIsNotSentAgainByItself() = runTest {
        state.value = fleet(once = false)
        val box = outbox()
        answer = { throw timeout }
        box.put("Hello")
        advanceTimeBy(600_000)
        assertEquals(1, sent.size)
        assertEquals(listOf(OutState.Unsure), box.states)
        // The owner's own wish sends it, as a new message.
        answer = { ok }
        box.again("m1")
        runCurrent()
        assertEquals(listOf("m1", "m2"), sent.map { it.id })
        assertEquals(listOf(OutState.Taken), box.states)
    }

    @Test
    fun oneThatSurelyWentNowhereGoesAgainAlsoThere() = runTest {
        state.value = fleet(once = false)
        val box = outbox()
        answer = { throw offlineError }
        box.put("Hello")
        runCurrent()
        assertEquals(listOf(OutState.Waiting), box.states)
        answer = { ok }
        advanceTimeBy(5_000)
        runCurrent()
        assertEquals(listOf(OutState.Taken), box.states)
    }

    @Test
    fun itWaitsForAnOfflineMachineAndGoesOnceItIsBack() = runTest {
        state.value = fleet(sessions = emptyList(), offline = listOf(s1))
        val box = outbox()
        box.put("Hello")
        advanceTimeBy(3_600_000)
        assertEquals(0, sent.size)
        assertEquals(listOf(OutState.Waiting), box.states)
        state.value = fleet()
        runCurrent()
        assertEquals(1, sent.size)
    }

    @Test
    fun aRestoredConnectionCutsTheWaitShort() = runTest {
        val box = outbox()
        answer = { throw ApiError.Unreachable(Exception("no route")) }
        box.put("Hello")
        runCurrent()
        state.value = fleet(link = Link.Reconnecting(null))
        advanceTimeBy(300_000)
        val before = sent.size
        answer = { ok }
        state.value = fleet()
        runCurrent()
        assertEquals(before + 1, sent.size)
        assertEquals(listOf(OutState.Taken), box.states)
    }

    @Test
    fun itOutlivesTheAppBeingKilledWhileItWasSent() = runTest {
        val driver = testDriver()
        val app = CoroutineScope(backgroundScope.coroutineContext + Job())
        val never = CompletableDeferred<CommandOutcome>()
        answer = { never.await() }
        outbox(driver, app).put("Hello", listOf(PastedImage(1, "jpg", "AAAA")))
        advanceTimeBy(500)
        app.cancel()
        answer = { ok }
        val again = outbox(driver)
        runCurrent()
        // The same message, said to have been tried.
        assertEquals(listOf(Sent("m1", "s1", "Hello", 1, null), Sent("m1", "s1", "Hello", 1, 500)), sent)
        assertEquals(listOf(OutState.Taken), again.states)
    }

    @Test
    fun messagesGoOneAtATimeInOrder() = runTest {
        val gate = CompletableDeferred<Unit>()
        answer = { gate.await(); ok }
        val box = outbox()
        box.put("One")
        box.put("Two")
        runCurrent()
        assertEquals(listOf("One"), sent.map { it.text })
        gate.complete(Unit)
        runCurrent()
        assertEquals(listOf("One", "Two"), sent.map { it.text })
    }

    @Test
    fun aRefusedOneStaysAndHoldsNoOtherBack() = runTest {
        val box = outbox()
        answer = { throw ApiError.Server(400, "a reply can't be that long") }
        box.put("One")
        runCurrent()
        answer = { ok }
        box.put("Two")
        advanceTimeBy(600_000)
        assertEquals(listOf("One", "Two"), sent.map { it.text })
        assertEquals(listOf(OutState.Refused, OutState.Taken), box.states)
        assertEquals("a reply can't be that long", box.messages.value.first().why)
    }

    @Test
    fun itsSessionGoneSaysSoButAMovedOneKeepsItsMessages() = runTest {
        answer = { throw offlineError }
        val box = outbox()
        box.put("Hello")
        runCurrent()
        // Missing for a moment, then back under another id.
        state.value = fleet(sessions = emptyList())
        advanceTimeBy(2_000)
        assertEquals(listOf(OutState.Waiting), box.states)
        state.value = fleet(sessions = listOf(s1.copy(sessionId = "s2")))
        answer = { ok }
        advanceTimeBy(60_000)
        assertEquals("s2", sent.last().session)
        assertEquals(listOf(OutState.Taken), box.states)
        // One for a session that is gone for good.
        state.value = fleet(sessions = emptyList())
        box.put("Hello again")
        advanceTimeBy(10_000)
        val last = box.messages.value.last()
        assertEquals(OutState.Refused to Outbox.GONE, last.state to last.why)
    }

    @Test
    fun oneThatArrivedWhileItsAnswerWasLostIsNotSentAgain() = runTest {
        val box = outbox()
        answer = { throw timeout }
        box.put("Hello")
        runCurrent()
        box.arrived("s1", mapOf("m1" to "u1"))
        advanceTimeBy(600_000)
        assertEquals(1, sent.size)
        assertTrue(box.messages.value.isEmpty())
    }

    @Test
    fun aRowIsOneMessagesOnly() = runTest {
        val box = outbox()
        box.put("Yes")
        box.put("Yes")
        runCurrent()
        box.arrived("s1", mapOf("m1" to "u1"))
        assertEquals(setOf("u1"), box.messages.value.single().known)
    }

    private fun Outbox.reply(text: String, card: String) = add(OutMessage(id(), "s1", "j1", text = text, createdAt = 0, card = card, dialog = card))

    /** It waited for the machine, and the session asks something else by then. */
    @Test
    fun anAnswerThatWaitedNeverAnswersAnotherQuestion() = runTest {
        state.value = fleet(sessions = emptyList(), offline = listOf(s1))
        val box = outbox()
        box.reply("Yes, go ahead with the plan.", "t1")
        advanceTimeBy(60_000)
        state.value = fleet(sessions = listOf(s1.copy(state = SessionState.Blocked, dialogHook = "t2")))
        advanceTimeBy(60_000)
        assertEquals(0, sent.size)
        assertEquals(OutState.Refused to Outbox.OVER, box.messages.value.single().let { it.state to it.why })
        // Nor one whose session has ended its turn meanwhile.
        state.value = fleet(sessions = emptyList(), offline = listOf(s1))
        box.reply("Red", "t3")
        advanceTimeBy(60_000)
        state.value = fleet(sessions = listOf(s1.copy(state = SessionState.Done)))
        advanceTimeBy(60_000)
        assertEquals(0, sent.size)
        // Its own question is still open: it goes.
        state.value = fleet(sessions = emptyList(), offline = listOf(s1))
        box.reply("Blue", "t4")
        advanceTimeBy(60_000)
        state.value = fleet(sessions = listOf(s1.copy(state = SessionState.Blocked, dialogHook = "t4")))
        runCurrent()
        assertEquals(listOf("Blue"), sent.map { it.text })
    }

    /** No machine says which plan is open, and one without the hook not which question: the conversation does. */
    @Test
    fun anAnswerGoesOnlyWhileItsPlanOrQuestionIsKnownToBeOpen() = runTest {
        state.value = fleet(once = false, sessions = listOf(s1.copy(state = SessionState.Blocked, status = SessionStatus.Waiting)))
        val box = outbox()
        box.reply("Yes, go ahead with the plan.", "planA")
        advanceTimeBy(3_600_000)
        assertEquals(listOf(OutState.Waiting) to 0, box.states to sent.size)
        // Another one by now.
        box.shows("s1", "planB")
        advanceTimeBy(60_000)
        assertEquals(0, sent.size)
        box.shows("s1", "planA")
        runCurrent()
        assertEquals(1, sent.size)
        // A machine that refuses the answer to any other question needs no such word.
        state.value = fleet(sessions = listOf(s1.copy(state = SessionState.Blocked, status = SessionStatus.Waiting)))
        box.reply("Red", "t5")
        runCurrent()
        assertEquals(listOf("Yes, go ahead with the plan.", "Red"), sent.map { it.text })
    }

    /** Its answer was lost, and the plan is settled: by it, or by someone else. */
    @Test
    fun anApprovalThatMayHaveArrivedIsNeverCalledNotDelivered() = runTest {
        val box = outbox()
        box.add(OutMessage(box.id(), "s1", "j1", text = "Yes, go ahead with the plan.", createdAt = 0, card = "p", plan = true))
        answer = { throw timeout }
        box.shows("s1", "p")
        runCurrent()
        box.shows("s1", null)
        box.over(box.messages.value.single())
        advanceTimeBy(600_000)
        assertEquals(1, sent.size)
        assertEquals(listOf(OutState.Unsure), box.states)
    }

    @Test
    fun aMessageJustWrittenWaitsForTheServersWordToo() = runTest {
        state.value = fleet(link = Link.Connecting)
        val box = outbox()
        box.put("Also rename the tab")
        box.now("m1")
        advanceTimeBy(60_000)
        assertEquals(0, sent.size)
        state.value = fleet(sessions = listOf(s1.copy(state = SessionState.Blocked, dialogHook = "t9", needs = "answer: Which color?")))
        advanceTimeBy(60_000)
        assertEquals(0, sent.size)
        state.value = fleet()
        runCurrent()
        assertEquals(1, sent.size)
    }

    /** The machine went away with it: it is known to deliver once, so the message waits under its id. */
    @Test
    fun aMachineThatWentOfflineWithAMessageGetsItAgainUnderTheSameId() = runTest {
        val box = outbox()
        answer = { state.value = fleet(sessions = emptyList(), offline = listOf(s1)); throw timeout }
        box.put("Hello")
        runCurrent()
        assertEquals(listOf(OutState.Waiting), box.states)
        assertTrue(box.messages.value.single().maybe)
        box.again("m1")
        answer = { ok }
        state.value = fleet()
        advanceTimeBy(60_000)
        assertEquals(listOf("m1", "m1"), sent.map { it.id })
        assertEquals(listOf(OutState.Taken), box.states)
    }

    @Test
    fun oneThatMayHaveArrivedBeforeItsSessionWentIsNotCalledUndelivered() = runTest {
        val box = outbox()
        answer = { throw timeout }
        box.put("Hello")
        runCurrent()
        state.value = fleet(sessions = emptyList())
        advanceTimeBy(60_000)
        assertEquals(Outbox.GONE, box.messages.value.single().why)
        assertEquals(KeptNote.Kind.Unsure, keptNotes(box.messages.value).values.single().kind)
    }

    @Test
    fun oneForASessionThatComesBackGoesAfterAll() = runTest {
        answer = { throw offlineError }
        val box = outbox()
        box.put("Hello")
        runCurrent()
        state.value = fleet(sessions = emptyList())
        advanceTimeBy(60_000)
        assertEquals(listOf(OutState.Refused), box.states)
        answer = { ok }
        state.value = fleet()
        advanceTimeBy(60_000)
        assertEquals(listOf(OutState.Taken), box.states)
    }

    /** The phone's clock is set back a day while a message waits for its next try. */
    @Test
    fun theWallClockDoesNotStretchAWait() = runTest {
        var wall = 100 * 24 * 3_600_000L
        val box = Outbox(testDriver(), state, backgroundScope, clock = { wall }, newId = { "m${++ids}" }, ticks = { testScheduler.currentTime }) { m, images, ago ->
            sent += Sent(m.id, m.session, m.text, images.size, ago)
            answer()
        }
        answer = { throw offlineError }
        box.put("Hello")
        runCurrent()
        wall -= 24 * 3_600_000L
        answer = { ok }
        advanceTimeBy(5_000)
        assertEquals(2, sent.size)
    }

    @Test
    fun whatTheMachineSaidOfOneItTookIsKept() = runTest {
        val box = outbox()
        answer = { CommandOutcome("mini-1", CommandResult(ok = true, error = "it is sent when the session next starts")) }
        box.put("Hello")
        runCurrent()
        box.unseen("m1", true)
        assertEquals("it is sent when the session next starts", box.messages.value.single().note)
    }

    /** The app comes back: what it knows of the session is from before it went away. */
    @Test
    fun oneThatWaitsGoesOnlyOnTheServersWord() = runTest {
        answer = { throw offlineError }
        val box = outbox()
        box.put("Also rename the tab")
        runCurrent()
        state.value = fleet(link = Link.Idle)
        answer = { ok }
        advanceTimeBy(600_000)
        state.value = fleet(link = Link.Connecting)
        advanceTimeBy(60_000)
        assertEquals(1, sent.size)
        // A question opened meanwhile, on a machine with a hook or without one.
        for (asks in listOf(s1.copy(state = SessionState.Blocked, dialogHook = "t9", needs = "answer: Which color?"), s1.copy(state = SessionState.Blocked, status = SessionStatus.Waiting, needs = "answer: Which color?"),
            // Asked on another session's board: it would take the message as the answer all the same.
            s1.copy(state = SessionState.Blocked, status = SessionStatus.Waiting, needs = "answer: Which color?", with = dev.pooltime.core.proto.With("shop lead", "lead")))) {
            state.value = fleet(sessions = listOf(asks))
            advanceTimeBy(60_000)
            assertEquals(1, sent.size)
        }
        state.value = fleet(sessions = listOf(s1.copy(state = SessionState.Working)))
        runCurrent()
        assertEquals(2, sent.size)
        // The first try surely went nowhere, so there is nothing to look for.
        assertNull(sent.last().ago)
    }

    /** Whoever is to answer it, the session waits at its question, and what it took waits with it. */
    @Test
    fun whatASessionTookWaitsForAQuestionThatIsOnAnothersBoardToo() {
        val covered = s1.copy(state = SessionState.Blocked, needs = "answer: Which color? (Red / Blue)", with = dev.pooltime.core.proto.With("shop lead", "lead"))
        val took = OutMessage("m1", "s1", text = "Hello", createdAt = 0, state = OutState.Taken, takenAt = 0)
        fun held(m: OutMessage, s: FleetSession) = (deliveryOf(m, Surroundings(s, null, Link.Live, question = false, open = null, reaches = false, now = 1_000)) as Delivery.Held).by
        assertEquals(HeldBy.Question, held(took, covered))
        assertEquals(HeldBy.Approval("approve Bash"), held(took, covered.copy(needs = "approve Bash")))
        // The answer to that question can't wait for it, nor is it too late.
        val answer = took.copy(card = "t1")
        assertEquals(HeldBy.Start, held(answer, covered))
        assertEquals(false, answerTooLate(answer, covered))
    }

    /** Its machine keeps it for a session that did not start: whatever that one is listed as, it doesn't have it. */
    @Test
    fun whatTheMachineKeepsIsNotWithTheSession() {
        val kept = OutMessage("m1", "s1", text = "Hello", createdAt = 0, state = OutState.Taken, takenAt = 0, note = "the reply is queued")
        val asks = s1.copy(state = SessionState.Blocked, needs = "answer: Which color? (Red / Blue)")
        for (m in listOf(kept, kept.copy(card = "t1"))) {
            for (s in listOf(s1.copy(state = SessionState.Done), asks, asks.copy(needs = "approve Bash"), null)) {
                val at = Surroundings(s, null, Link.Live, question = s == asks, open = "t1", reaches = true, now = 1_000_000)
                assertEquals(Delivery.Held(HeldBy.Machine("the reply is queued")), deliveryOf(m, at), "${s?.needs}")
            }
        }
        val removed = Surroundings(null, null, Link.Live, question = false, open = null, reaches = true, now = 1_000_000, gone = true)
        assertEquals(Delivery.Ended, deliveryOf(kept, removed))
    }

    @Test
    fun allOfARemovedSessionsMessagesSaySo() = runTest {
        answer = { throw offlineError }
        val box = outbox()
        for (t in listOf("One", "Two", "Three")) box.put(t)
        runCurrent()
        state.value = fleet(sessions = emptyList())
        advanceTimeBy(60_000)
        assertEquals(List(3) { OutState.Refused to Outbox.GONE }, box.messages.value.map { it.state to it.why })
    }

    @Test
    fun oneItsSessionTookIsForgottenAWeekAfterTheSession() = runTest {
        val box = outbox()
        box.put("Hello")
        runCurrent()
        advanceTimeBy(8 * 24 * 3_600_000L)
        state.value = fleet(sessions = listOf(s1.copy(detail = "still there")))
        runCurrent()
        assertEquals(listOf(OutState.Taken), box.states)
        state.value = fleet(sessions = emptyList())
        advanceTimeBy(6 * 24 * 3_600_000L)
        state.value = fleet(sessions = listOf(s1.copy(sessionId = "other", jobId = "other")))
        runCurrent()
        assertEquals(listOf(OutState.Taken), box.states)
        advanceTimeBy(2 * 24 * 3_600_000L)
        state.value = fleet(sessions = emptyList())
        runCurrent()
        assertEquals(emptyList(), box.states)
    }

    @Test
    fun oneWithTheSessionCanNotBeTakenBack() = runTest {
        val box = outbox()
        box.put("Hello")
        runCurrent()
        assertNull(box.takeBack("m1"))
        assertEquals("Hello", box.takeBack("m1", taken = true)?.message?.text)
    }

    @Test
    fun anUnsureAnswerSentAgainStaysTheAnswerWhileItsQuestionIsOpen() = runTest {
        state.value = fleet(once = false, sessions = listOf(s1.copy(state = SessionState.Blocked, dialogHook = "t1")))
        val box = outbox()
        answer = { throw timeout }
        box.reply("Red", "t1")
        runCurrent()
        assertEquals(listOf(OutState.Unsure), box.states)
        answer = { ok }
        box.again("m1", open = "t1")
        runCurrent()
        assertEquals("t1" to OutState.Taken, box.messages.value.single().let { it.card to it.state })
    }

    @Test
    fun anAnswerSentAgainIsWordsForTheSession() = runTest {
        val box = outbox()
        answer = { throw ApiError.Server(409, "moved on", "moved_on") }
        box.add(OutMessage(box.id(), "s1", "j1", text = "Red", createdAt = 0, card = "t1", dialog = "t1"))
        runCurrent()
        val m = box.messages.value.single()
        assertEquals(OutState.Refused to Outbox.OVER, m.state to m.why)
        answer = { ok }
        box.again(m.id)
        runCurrent()
        val fresh = box.messages.value.single()
        assertNotEquals(m.id, fresh.id)
        assertNull(fresh.dialog)
        assertNull(fresh.card)
        assertEquals(OutState.Taken, fresh.state)
    }

    /** Its words mean nothing outside the dialog they were given in. */
    @Test
    fun anAnswerToWhatWasShownNeverBecomesWordsForTheSession() = runTest {
        val s1 = s1.copy(state = SessionState.Blocked)
        for (failure in listOf(ApiError.Server(409, "moved on", "moved_on"), ApiError.Server(409, "it asks something else", "not_as_shown"), timeout)) {
            val caps = listOf("reply", Capability.REPLY_AS_SHOWN)
            state.value = SessionsState(Snapshot(listOf(MachineInfo("mini-1", online = true, capabilities = listOf("reply", Capability.SHOWN_ANSWERS))), listOf(s1), caps), Link.Live)
            val box = outbox()
            box.mayAnswer = { true }
            answer = { throw failure }
            val refs = listOf("Q1", "Q2").map { BoardRef("j9", "answer-$it", it, "$it?", send = "$it: 1", option = "Yes", dialog = "t1", asker = "s1", shown = ShownQuestion("$it?")) }
            box.add(
                OutMessage(
                    box.id(), "s1", "j1", text = "Q1? Yes\nQ2? Yes", createdAt = 0, card = "t1", dialog = "t1", board = refs[0], also = refs.drop(1),
                    answers = refs.map { DialogAnswer(it.asked, listOf("Yes")) }, shown = refs.map { it.shown!! },
                ),
            )
            runCurrent()
            val m = box.messages.value.single()
            // From the chat, where no question is open, or from a board that sends it another way.
            for (board in listOf(null, refs[0].copy(dialog = null, asker = null, shown = null))) {
                box.again(box.messages.value.single().id, open = null, board = board)
                runCurrent()
                val now = box.messages.value.single()
                assertEquals(listOf(m.dialog, m.card, m.answers, m.shown, m.refs), listOf(now.dialog, now.card, now.answers, now.shown, now.refs), "$failure")
            }
            box.clearAll()
        }
    }
}
