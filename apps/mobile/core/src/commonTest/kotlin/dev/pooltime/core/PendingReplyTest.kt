package dev.pooltime.core

import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.drafts.PlanDraft
import dev.pooltime.core.drafts.QuestionDraft
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.outbox.Delivery
import dev.pooltime.core.outbox.DialogAnswer
import dev.pooltime.core.outbox.HeldBy
import dev.pooltime.core.outbox.KeptNote
import dev.pooltime.core.outbox.Outbox
import dev.pooltime.core.outbox.keptNotes
import dev.pooltime.core.outbox.WaitsOn
import dev.pooltime.core.outbox.Why
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.transcript.Item
import dev.pooltime.core.transcript.Picks
import dev.pooltime.core.transcript.questionsOf
import dev.pooltime.core.vm.SessionDetailViewModel
import androidx.lifecycle.viewModelScope
import io.ktor.client.engine.mock.MockRequestHandleScope
import io.ktor.client.engine.mock.respond
import io.ktor.client.request.HttpResponseData
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpMethod
import io.ktor.http.HttpStatusCode
import io.ktor.http.content.OutgoingContent
import io.ktor.http.headersOf
import io.ktor.utils.io.ByteChannel
import io.ktor.utils.io.writeStringUtf8
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.Job
import kotlinx.coroutines.Runnable
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlin.coroutines.CoroutineContext
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/**
 * A message sent from the session screen is in one place at a time: the composer, then a bubble
 * that says where it is, until the conversation shows it. It never leaves in between.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class PendingReplyTest {
    private val creds = Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")
    private val json = headersOf(HttpHeaders.ContentType, "application/json")

    @AfterTest
    fun tearDown() = Dispatchers.resetMain()

    private val asks = """{"offset":10,"uuid":"a1","role":"assistant","blocks":[{"type":"tool_use","id":"t1","name":"AskUserQuestion","input":{"questions":[{"question":"Which color?","header":"Color","multiSelect":false,"options":[{"label":"Red"},{"label":"Blue"}]}]}}]}"""
    private val done = """{"offset":10,"uuid":"a1","role":"assistant","blocks":[{"type":"text","text":"Done."}]}"""
    private fun said(text: String, uuid: String = "u1") = """{"offset":20,"uuid":"$uuid","role":"user","origin":"human","blocks":[{"type":"text","text":"$text"}]}"""

    /** A fleet with one session, whose conversation is [rows]. */
    private inner class Rig(val scope: TestScope, var rows: List<String>, var session: String = """"state":"working","status":"busy","activity":{"kind":"active"}""", val once: Boolean = true) {
        val sent = ArrayList<JsonObject>()
        var answer: suspend MockRequestHandleScope.() -> HttpResponseData = { respond("""{"machine":"mini-1","result":{"ok":true}}""", HttpStatusCode.OK, json) }
        val messages = ArrayList<String>()
        val undos = ArrayList<SessionDetailViewModel.Undo>()
        private fun snapshot(): String {
            val caps = if (once) """["reply","reply_once"]""" else """["reply"]"""
            return """{"machines":[{"name":"mini-1","online":true,"capabilities":$caps}],"server_capabilities":$caps,"sessions":[{"session_id":"s1","job_id":"j1","machine":"mini-1","name":"tidy-up",$session}]}"""
        }
        private val engine = testEngine(scope.testScheduler) { req ->
            val path = req.url.encodedPath
            when {
                path.endsWith("/events") -> {
                    val stream = ByteChannel(autoFlush = true)
                    stream.writeStringUtf8("event: snapshot\ndata: ${snapshot()}\n\n")
                    respond(stream, HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "text/event-stream"))
                }
                path.endsWith("/transcript") -> {
                    // Stays open, as the server's does.
                    val stream = ByteChannel(autoFlush = true)
                    stream.writeStringUtf8("event: history\ndata: {\"entries\":[${rows.joinToString(",")}]}\n\n")
                    respond(stream, HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "text/event-stream"))
                }
                req.method == HttpMethod.Get -> respond(snapshot(), HttpStatusCode.OK, json)
                else -> {
                    sent += Json.parseToJsonElement((req.body as OutgoingContent.ByteArrayContent).bytes().decodeToString()).jsonObject
                    answer()
                }
            }
        }
        private val conn = ConnectionRepository(CredentialStore(MemoryStore()).apply { save(creds) }) { s, _, t -> FleetApi(engine, s, t) }
        val repo = SessionsRepository(conn, scope.backgroundScope, clock = { scope.testScheduler.currentTime })
        private val drafts = DraftStore(testDriver(), scope.backgroundScope)
        val outbox = Outbox(testDriver(), repo, scope.backgroundScope) { scope.testScheduler.currentTime }
        val vm = screen()

        /** The session's screen, opened (once more); its rows are built on [compute]. */
        fun screen(compute: CoroutineDispatcher = StandardTestDispatcher(scope.testScheduler)) = SessionDetailViewModel(
            "s1", repo, conn, drafts, compute = compute, clock = { scope.testScheduler.currentTime }, outbox = outbox,
        )

        init {
            scope.backgroundScope.launch { vm.messages.collect { messages += it } }
            scope.backgroundScope.launch { vm.undo.collect { undos += it } }
        }

        /** Where building the rows takes its time: the first to start there does that. */
        fun slowRows() = object : CoroutineDispatcher() {
            private var rows: Job? = null

            override fun dispatch(context: CoroutineContext, block: Runnable) {
                if (rows == null) rows = context[Job]
                val slow = context[Job] === rows
                scope.backgroundScope.launch {
                    if (slow) delay(50)
                    block.run()
                }
            }
        }

        suspend fun open() {
            repo.refresh()
            vm.startTranscript()
            settle()
        }

        /** The next snapshot, once a reply's own guess at the session's state is over. */
        fun report() {
            settle(5_000)
            again()
        }

        /** The stream anew: it starts with a snapshot. */
        fun again() {
            repo.stop()
            repo.start()
            settle()
        }

        fun settle(ms: Long = 1_200) {
            scope.advanceTimeBy(ms)
            scope.runCurrent()
        }

        val kept get() = vm.transcript.value.items.filterIsInstance<Item.UserText>().filter { it.pending }

        fun send(text: String) {
            vm.onComposer(text, text.length)
            vm.sendReply()
        }
    }

    private fun rig(rows: List<String> = listOf(done), session: String? = null, once: Boolean = true, block: suspend Rig.() -> Unit) = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val r = if (session == null) Rig(this, rows, once = once) else Rig(this, rows, session, once)
        try {
            r.open()
            r.block()
        } finally {
            r.vm.viewModelScope.cancel()
            runCurrent()
        }
    }

    @Test
    fun itLeavesTheComposerForABubbleAtOnceAndTheBubbleForTheConversation() = rig {
        val gate = CompletableDeferred<Unit>()
        val ok = answer
        answer = { gate.await(); ok() }
        send("Also rename the tab")
        settle(1)
        assertEquals("", vm.ui.value.reply)
        assertEquals(listOf("Also rename the tab" to Delivery.Sending), kept.map { it.text to it.kept!!.delivery })
        gate.complete(Unit)
        settle(1)
        assertEquals(Delivery.Held(HeldBy.Work), kept.single().kept!!.delivery)
        // However long the session works before it reads it.
        settle(120_000)
        assertEquals(1, kept.size)
        assertEquals(1, sent.size)
        rows = rows + said("Also rename the tab")
        vm.stopTranscript()
        vm.startTranscript()
        settle()
        assertEquals(emptyList(), kept)
        assertEquals("Also rename the tab", (vm.transcript.value.items.last() as Item.UserText).text)
    }

    /** Its screen was left and opened again before the conversation had it: the app crashed, each time. */
    @Test
    fun aSessionOpensAgainWhileAMessageToItIsNotInTheConversationYet() = rig {
        send("Also rename the tab")
        settle()
        assertEquals(1, sent.size)
        // On a device what a screen starts runs at once, and its rows can be there before the rest of it is.
        val atOnce = UnconfinedTestDispatcher(scope.testScheduler)
        Dispatchers.setMain(atOnce)
        val again = screen(atOnce)
        try {
            again.startTranscript()
            settle()
            assertEquals(listOf("Also rename the tab"), again.transcript.value.items.filterIsInstance<Item.UserText>().map { it.text })
        } finally {
            again.viewModelScope.cancel()
        }
    }

    /** What went wrong in #451: with a question open the message was shown nowhere, and lost to its owner. */
    @Test
    fun aMessageToASessionThatWaitsForItsOwnerStaysInView() = rig(listOf(asks), """"state":"blocked","status":"waiting","waiting_for":"permission prompt","needs":"approve Bash"""") {
        assertNotNull(vm.transcript.value.question)
        vm.answer(cardOf("t1"), "Red", listOf(DialogAnswer("Which color?", listOf("Red"))))
        settle(5_000)
        // For its question, answer by answer.
        assertEquals("t1", sent.single()["dialog"]!!.jsonPrimitive.content)
        report()
        assertEquals("Red", sent.single()["answers"]!!.jsonArray.single().jsonObject["picked"]!!.jsonArray.single().jsonPrimitive.content)
        // The card is away, the answer is there and says what it waits for, for as long as it does.
        assertNull(vm.transcript.value.question)
        settle(120_000)
        assertEquals(Delivery.Held(HeldBy.Approval("approve Bash")), kept.single().kept!!.delivery)
        assertTrue(kept.single().kept!!.answer)
    }

    /** A session at a question that only its machine knows of ([n] questions), with a hook beside it or not. */
    private fun unwritten(n: Int, hook: Boolean): String {
        val one = { q: String -> """{"question":"$q","options":[{"label":"Red","description":"warm"},{"label":"Blue"}]}""" }
        val all = listOf("Which color?", "Which size?").take(n).joinToString(",") { one(it) }
        val beside = if (hook) ""","dialog_hook":"unwritten:1"""" else ""
        return """"state":"blocked","status":"waiting","needs":"answer: Which color? (Red · Blue)","dialog":"unwritten:1","question":{"tool_use_id":"unwritten:1","at":1000,"questions":[$all]}$beside"""
    }

    /** #560: it was nowhere, as the conversation doesn't have it until it is answered. */
    @Test
    fun aQuestionThatIsNotInTheConversationIsAskedAndAnsweredHere() = rig(session = unwritten(1, hook = false)) {
        val card = assertNotNull(vm.transcript.value.question)
        assertEquals("unwritten:1", card.id)
        val asked = questionsOf(card.input).single()
        assertEquals("Which color?" to listOf("Red", "Blue"), asked.question to asked.options.map { it.label })
        assertEquals("warm", asked.options.first().description)
        assertFalse(vm.transcript.value.onlyInSession)
        vm.answer(cardOf("unwritten:1"), "Red", listOf(DialogAnswer("Which color?", listOf("Red"))))
        settle(1)
        assertEquals("unwritten:1", sent.single()["dialog"]!!.jsonPrimitive.content)
        assertNull(vm.transcript.value.question)
        // It comes into the conversation with its answer, by its own id.
        val result = """{"offset":30,"uuid":"u2","role":"user","at":"1970-01-01T00:00:09Z","blocks":[{"type":"tool_result","tool_use_id":"t1","text":"User has answered your questions: \"Which color?\"=\"Red\". You can now continue."}]}"""
        rows = rows + asks.replace("a1", "a2") + result
        vm.stopTranscript()
        vm.startTranscript()
        settle()
        assertEquals(emptyList(), kept)
        assertNull(vm.transcript.value.question, "answered, though the list doesn't say so yet")
    }

    @Test
    fun severalQuestionsThatNothingHereCanAnswerAreOnlyShown() = rig(session = unwritten(2, hook = false)) {
        assertEquals(2, questionsOf(assertNotNull(vm.transcript.value.question).input).size)
        assertTrue(vm.transcript.value.onlyInSession)
        // A message is no answer to it: it waits.
        send("Also rename the tab")
        settle(60_000)
        assertEquals(0, sent.size)
        assertEquals(Delivery.Waiting(WaitsOn.Question("Which color?")), kept.single().kept!!.delivery)
        // With a hook beside it each takes its pick, and a message still is no answer.
        session = unwritten(2, hook = true)
        again()
        assertFalse(vm.transcript.value.onlyInSession)
        settle(60_000)
        assertEquals(0, sent.size)
        vm.answer(cardOf("unwritten:1"), "Which color?: Red\nWhich size?: Blue", listOf(DialogAnswer("Which color?", listOf("Red")), DialogAnswer("Which size?", listOf("Blue"))))
        settle(1)
        assertEquals("unwritten:1", sent.single()["dialog"]!!.jsonPrimitive.content)
    }

    /** Its machine takes it by the id from before, and refuses it if it is another question. */
    @Test
    fun anAnswerKeptForAQuestionThatIsInTheConversationByNowStillGoes() = rig(session = unwritten(1, hook = true)) {
        val ok = answer
        answer = { respond("""{"error":"away","code":"try_again"}""", HttpStatusCode.Conflict, json) }
        vm.answer(cardOf("unwritten:1"), "Red", listOf(DialogAnswer("Which color?", listOf("Red"))))
        settle(1)
        val before = sent.size
        answer = ok
        session = """"state":"blocked","status":"waiting","needs":"answer: Which color? (Red · Blue)","dialog":"t1","dialog_hook":"t1""""
        again()
        settle(120_000)
        assertTrue(sent.size > before)
        assertEquals("unwritten:1", sent.last()["dialog"]!!.jsonPrimitive.content)
        assertTrue(kept.none { it.kept!!.delivery is Delivery.Refused })
    }

    /** Another session has the question on its board: here it is open all the same. */
    @Test
    fun aQuestionOnAnotherSessionsBoardCanBeAnsweredWhereItIsAsked() = rig(listOf(asks), """"state":"blocked","needs":"answer: Which color? (Red / Blue)","with":{"name":"shop lead","session":"lead"}""") {
        assertNotNull(vm.transcript.value.question)
    }

    /** With nothing in front of it, an answer never says it waits for the question it answers. */
    @Test
    fun anAnswerItsQuestionNeverTookSaysSo() = rig(listOf(asks), """"state":"blocked","status":"waiting"""") {
        vm.answer(cardOf("t1"), "Red", listOf(DialogAnswer("Which color?", listOf("Red"))))
        settle(5_000)
        report()
        assertEquals(Delivery.Held(HeldBy.Start), kept.single().kept!!.delivery)
        settle(120_000)
        assertEquals(Delivery.NotSeen, kept.single().kept!!.delivery)
        assertEquals(1, sent.size)
    }

    /** The other half: 30 seconds after it was sent to a session that did not work, it was gone. */
    @Test
    fun oneThatTheSessionNeverShowsStaysAndSaysSo() = rig(session = """"state":"done"""") {
        send("Hello?")
        report()
        assertEquals(1, kept.size)
        settle(120_000)
        assertEquals(Delivery.NotSeen, kept.single().kept!!.delivery)
        // The session list says so too.
        assertEquals(KeptNote.Kind.Unsure, keptNotes(outbox.messages.value).values.single().kind)
        assertEquals(1, sent.size)
        // Sent again by its owner.
        vm.sendAgain(kept.single().kept!!.id)
        settle(1)
        assertEquals(2, sent.size)
        assertEquals(1, kept.size)
    }

    @Test
    fun aRefusedAnswerBringsItsCardBackAndStays() = rig(listOf(asks), """"state":"blocked"""") {
        answer = { respond("""{"error":"moved on","code":"moved_on"}""", HttpStatusCode.Conflict, json) }
        vm.answer(cardOf("t1"), "Red")
        settle()
        assertEquals(Delivery.Refused(Why.QuestionOver), kept.single().kept!!.delivery)
        assertNotNull(vm.transcript.value.question)
    }

    @Test
    fun aMessageDoesNotAnswerAQuestionThatOpenedMeanwhile() = rig(session = """"state":"blocked","dialog_hook":"t9","needs":"answer: Which color?"""") {
        send("Also rename the tab")
        settle(60_000)
        assertEquals(0, sent.size)
        assertEquals(Delivery.Waiting(WaitsOn.Question("Which color?")), kept.single().kept!!.delivery)
        session = """"state":"working""""
        again()
        assertEquals("Also rename the tab", sent.single()["text"]!!.jsonPrimitive.content)
        // It waited for a question: it says that it answers none.
        assertEquals("", sent.single()["dialog"]!!.jsonPrimitive.content)
    }

    /** With no question to show, nobody can have meant it as the answer: it goes at once, and as none. */
    @Test
    fun oneForASessionThatIsOnlyMarkedAsWaitingGoesAtOnceAsNoAnswer() = rig(session = """"state":"blocked","status":"waiting","dialog_hook":"t9"""") {
        // The screen is on: it knows what the session does as the message is written.
        scope.backgroundScope.launch { vm.ui.collect {} }
        settle()
        send("Also rename the tab")
        settle()
        assertEquals("", sent.single()["dialog"]!!.jsonPrimitive.content)
    }

    @Test
    fun aDeletedOneComesBackAsItWas() = rig(session = """"state":"done"""", once = false) {
        answer = { respond("""{"error":"no"}""", HttpStatusCode.GatewayTimeout, json) }
        val undo = ArrayList<SessionDetailViewModel.Undo>()
        scope.backgroundScope.launch { vm.undo.collect { undo += it } }
        send("Ship it")
        settle()
        assertEquals(Delivery.Unsure("no"), kept.single().kept!!.delivery)
        vm.deleteKept(kept.single().kept!!.id)
        settle(1)
        assertEquals(emptyList(), kept)
        undo.single().undo()
        settle()
        assertEquals(listOf("Ship it" to Delivery.Unsure("no")), kept.map { it.text to it.kept!!.delivery })
        assertEquals(1, sent.size)
    }

    @Test
    fun editPutsItAboveWhatIsTypedAndRenumbersItsImages() = rig {
        answer = { respond("""{"error":"too long"}""", HttpStatusCode.BadRequest, json) }
        vm.addImage("jpg", "AAAA")
        send("[Image #1] as in this")
        settle()
        assertEquals(Delivery.Refused(Why.Said("too long")), kept.single().kept!!.delivery)
        vm.addImage("jpg", "BBBB")
        vm.onComposer("[Image #1] also", 15)
        val undo = ArrayList<SessionDetailViewModel.Undo>()
        scope.backgroundScope.launch { vm.undo.collect { undo += it } }
        settle(1)
        vm.editKept(kept.single().kept!!.id)
        settle(1)
        assertEquals(emptyList(), kept)
        assertEquals("[Image #2] as in this\n\n[Image #1] also", vm.ui.value.reply)
        assertEquals(mapOf(1 to "BBBB", 2 to "AAAA"), vm.ui.value.images.associate { it.id to it.data })
        undo.single().undo()
        settle(1)
        assertEquals("[Image #1] also", vm.ui.value.reply)
        assertEquals("[Image #1] as in this", kept.single().text)
    }

    private val offline: suspend MockRequestHandleScope.() -> HttpResponseData =
        { respond("""{"error":"machine mini-1 is offline (or still reconnecting)"}""", HttpStatusCode.NotFound, json) }

    /** Words typed while a question was open are not on its card: they must not go with it. */
    @Test
    fun editingWhatWasTypedToAQuestionPutsItInTheComposer() = rig(listOf(asks), """"state":"blocked"""") {
        answer = offline
        send("Neither, do the logo first")
        settle(1)
        vm.editKept(kept.single().kept!!.id)
        settle(1)
        assertEquals("Neither, do the logo first", vm.ui.value.reply)
        assertEquals(emptyList(), kept)
        assertNotNull(vm.transcript.value.question)
    }

    private fun plan(id: String, offset: Int) =
        """{"offset":$offset,"uuid":"$id","role":"assistant","blocks":[{"type":"tool_use","id":"$id","name":"ExitPlanMode","input":{"plan":"Do $id"}}]}"""

    /** The connection was away while the plan was refused in a terminal and another one came. */
    @Test
    fun anApprovalThatWaitedDoesNotApproveTheNextPlan() = rig(listOf(plan("planA", 10)), """"state":"blocked","status":"waiting"""", once = false) {
        assertEquals("planA", vm.transcript.value.plan?.id)
        vm.stopTranscript()
        repo.stop()
        settle()
        vm.answer(cardOf("planA"), "Yes, go ahead with the plan.")
        settle()
        assertEquals(0, sent.size)
        rows = rows + """{"offset":20,"uuid":"r1","role":"user","blocks":[{"type":"tool_result","tool_use_id":"planA","text":"The user refused the plan."}]}""" + plan("planB", 30)
        // Step by step: the sessions are live before the conversation's rows are.
        repo.start()
        vm.startTranscript()
        repeat(200) { scope.testScheduler.advanceTimeBy(1); scope.runCurrent() }
        settle(60_000)
        assertEquals(0, sent.size)
        assertEquals("planB", vm.transcript.value.plan?.id)
        assertEquals(Delivery.Refused(Why.QuestionOver), kept.single().kept!!.delivery)
    }

    /** The next card may be open before the last one is off the screen. */
    @Test
    fun anAnswerIsForTheCardItWasGivenOn() {
        fun over(id: String, n: Int) = """{"offset":$n,"uuid":"r$n","role":"user","blocks":[{"type":"tool_result","tool_use_id":"$id","text":"Answered in a terminal."}]}"""
        val asksNext = asks.replace("\"t1\"", "\"t2\"").replace("a1", "a3").replace("Which color?", "Which wall?")
        for (once in listOf(true, false)) {
            rig(listOf(plan("planA", 10), over("planA", 20), plan("planB", 30)), """"state":"blocked","status":"waiting"""", once = once) {
                assertEquals("planB", vm.transcript.value.plan?.id)
                vm.answer(cardOf("planA"), "Yes, go ahead with the plan.")
                settle(60_000)
                assertEquals(emptyList(), sent.mapNotNull { it["dialog"]?.jsonPrimitive?.content }.filter { it != "planA" })
                if (!once) assertEquals(0, sent.size, "this machine would take it for planB")
                assertEquals("planB", vm.transcript.value.plan?.id, "still to be answered")
            }
            rig(listOf(asks, over("t1", 20), asksNext), """"state":"blocked","status":"waiting"""", once = once) {
                vm.answer(cardOf("t1"), "Red", listOf(DialogAnswer("Which color?", listOf("Red"))))
                settle(60_000)
                assertEquals(emptyList(), sent.mapNotNull { it["dialog"]?.jsonPrimitive?.content }.filter { it != "t1" })
                if (!once) assertEquals(0, sent.size)
                assertEquals("t2", vm.transcript.value.question?.id)
            }
        }
    }

    /** The connection goes in the moment of the tap, and what the device has of the conversation is older than the card: the answer waits, and goes to its card. */
    @Test
    fun anAnswerGivenAsTheConnectionGoesStillGoesToItsCard() {
        for (once in listOf(true, false)) for (plan in listOf(true, false)) rig(session = """"state":"blocked","status":"waiting"""", once = once) {
            val id = if (plan) "planA" else "t1"
            repo.stop()
            vm.stopTranscript()
            settle()
            vm.answer(cardOf(id), if (plan) "Yes, go ahead with the plan." else "Red", if (plan) emptyList() else listOf(DialogAnswer("Which color?", listOf("Red"))))
            settle()
            assertEquals(0, sent.size)
            rows = listOf(said("Paint it", "u0").replace("20", "5"), if (plan) plan("planA", 10) else asks.replace("a1", "a2"))
            vm.startTranscript()
            repo.start()
            settle(60_000)
            // An older machine knows only questions by their id, and would refuse a plan's.
            assertEquals(id.takeIf { once || !plan }, sent.single()["dialog"]?.jsonPrimitive?.content, "once $once, plan $plan")
            assertTrue(kept.none { it.kept!!.delivery is Delivery.Refused })
        }
    }

    /** What is written about a plan goes with its plan, and no sooner. */
    @Test
    fun whatIsWrittenAboutAPlanStaysUntilThePlanIsOver() = rig(listOf(plan("planA", 10)), """"state":"blocked","status":"waiting"""") {
        val words = PlanDraft("planA", "Not the lamp", open = true)
        vm.savePlan(words)
        settle()
        assertEquals(words, vm.planDraft("planA"))
        assertNull(vm.planDraft("planB"))
        // Its answer is on its way, and can be taken back.
        vm.answer(cardOf("planA"), "No, keep planning: Not the lamp")
        settle()
        assertNull(vm.transcript.value.plan)
        assertEquals(words, vm.planDraft("planA"))
        rows = rows + """{"offset":20,"uuid":"r1","role":"user","blocks":[{"type":"tool_result","tool_use_id":"planA","text":"The user doesn't want to proceed: Not the lamp"}]}"""
        vm.stopTranscript()
        vm.startTranscript()
        settle()
        assertNull(vm.planDraft("planA"))
    }

    /** The server's word is there before the rows are built from it: a plan or question not among them yet isn't over. */
    @Test
    fun whatIsWrittenIsThereAfterTheAppWasKilled() {
        rig(listOf(plan("planA", 10)), """"state":"blocked","status":"waiting"""") {
            val words = PlanDraft("planA", "Not the lamp", open = true)
            vm.savePlan(words)
            settle()
            val again = screen(slowRows())
            settle()
            again.startTranscript()
            settle()
            assertEquals("planA", again.transcript.value.plan?.id)
            assertEquals(words, again.planDraft("planA"))
            again.viewModelScope.cancel()
        }
        rig(listOf(asks), """"state":"blocked","status":"waiting"""") {
            val picks = QuestionDraft("t1", Picks(chosen = mapOf(0 to setOf("Blue"))))
            vm.saveQuestion("t1", picks.picks, picks.page)
            settle()
            val again = screen(slowRows())
            settle()
            again.startTranscript()
            settle()
            assertEquals("t1", again.transcript.value.question?.id)
            assertEquals(picks, again.questionDraft("t1"))
            again.viewModelScope.cancel()
        }
    }

    @Test
    fun whatIsPickedGoesWithItsQuestion() = rig(listOf(asks), """"state":"blocked","status":"waiting"""") {
        vm.saveQuestion("t1", Picks(chosen = mapOf(0 to setOf("Blue"))), 0)
        settle()
        assertNotNull(vm.questionDraft("t1"))
        rows = rows + """{"offset":30,"uuid":"u2","role":"user","blocks":[{"type":"tool_result","tool_use_id":"t1","text":"User has answered your questions: \"Which color?\"=\"Red\"."}]}"""
        vm.stopTranscript()
        vm.startTranscript()
        settle()
        assertNull(vm.questionDraft("t1"))
    }

    /** As the picks of a question do: they are still on its card. */
    @Test
    fun editingWhatWasSaidToAPlanGivesItBackToItsCardOnly() = rig(listOf(plan("planA", 10)), """"state":"blocked","status":"waiting"""") {
        answer = offline
        // As typed, with what stands around it.
        vm.savePlan(PlanDraft("planA", " Not the lamp ", open = false))
        vm.answer(cardOf("planA"), "No, keep planning:  Not the lamp ")
        settle(1)
        vm.editKept(kept.single().kept!!.id)
        settle(1)
        assertEquals("", vm.ui.value.reply)
        assertEquals(emptyList(), kept)
        assertEquals("planA", vm.transcript.value.plan?.id)
        assertEquals(PlanDraft("planA", " Not the lamp ", open = true), vm.planDraft("planA"))
        // Words its card doesn't have go in the composer.
        send("Do the logo first")
        settle(1)
        vm.editKept(kept.single().kept!!.id)
        settle(1)
        assertEquals("Do the logo first", vm.ui.value.reply)
    }

    /** It came into the conversation in the moment its card was tapped. */
    @Test
    fun anAnswerToAQuestionThatJustCameIntoTheConversationIsFoundThere() = rig(listOf(asks), """"state":"blocked","status":"waiting"""") {
        val card = assertNotNull(vm.transcript.value.question).copy(id = "unwritten:1")
        vm.answer(card, "Red", listOf(DialogAnswer("Which color?", listOf("Red"))))
        settle()
        assertEquals("t1", sent.single()["dialog"]!!.jsonPrimitive.content)
        assertNull(vm.transcript.value.question)
        rows = rows + """{"offset":30,"uuid":"u2","role":"user","blocks":[{"type":"tool_result","tool_use_id":"t1","text":"User has answered your questions: \"Which color?\"=\"Red\". You can now continue."}]}"""
        vm.stopTranscript()
        vm.startTranscript()
        settle()
        assertEquals(emptyList(), kept)
    }

    /** Where the machine takes an approval only for its own plan, it needs no open screen, and says which plan. */
    @Test
    fun anApprovalNamesItsPlan() = rig(listOf(plan("planA", 10)), """"state":"blocked","status":"waiting"""") {
        answer = { respond("""{"error":"another plan is open","code":"moved_on"}""", HttpStatusCode.Conflict, json) }
        vm.answer(cardOf("planA"), "Yes, go ahead with the plan.")
        settle()
        assertEquals("planA", sent.single()["dialog"]!!.jsonPrimitive.content)
        assertEquals(Delivery.Refused(Why.QuestionOver), kept.single().kept!!.delivery)
    }

    @Test
    fun anOlderMachineGetsAnApprovalWithoutItsPlansId() = rig(listOf(plan("planA", 10)), """"state":"blocked","status":"waiting"""", once = false) {
        vm.answer(cardOf("planA"), "Yes, go ahead with the plan.")
        settle()
        assertEquals("Yes, go ahead with the plan.", sent.single()["text"]!!.jsonPrimitive.content)
        assertNull(sent.single()["dialog"])
    }

    /** One that fails again and again keeps the next ones back: they say so and can be taken back. */
    @Test
    fun theOneBehindAnotherSaysSo() = rig {
        answer = { respond("""{"machine":"mini-1","result":{"ok":false,"error":"image #1 is over the limit"}}""", HttpStatusCode.OK, json) }
        send("One")
        send("Two")
        settle(120_000)
        assertEquals(
            listOf(Delivery.Waiting(WaitsOn.Another("image #1 is over the limit"), maybe = true), Delivery.Waiting(WaitsOn.Turn)),
            kept.map { it.kept!!.delivery },
        )
    }

    @Test
    fun undoingAnEditIsOverOnceItIsSent() = rig {
        answer = offline
        send("One")
        settle(1)
        vm.onComposer("Two", 3)
        vm.editKept(kept.single().kept!!.id)
        settle(1)
        assertEquals("One\n\nTwo", vm.ui.value.reply)
        vm.sendReply()
        settle(1)
        undos.single().undo()
        settle(1)
        assertEquals("", vm.ui.value.reply)
        assertEquals(listOf("One\n\nTwo"), kept.map { it.text })
    }

    @Test
    fun theSameWordsOnceMoreAreAnotherMessage() = rig(rows = listOf(done, said("Yes", "u0"))) {
        send("Yes")
        settle()
        assertEquals(1, kept.size)
        rows = rows + """{"offset":30,"uuid":"u1","role":"user","origin":"human","blocks":[{"type":"text","text":"Yes"}]}"""
        vm.stopTranscript()
        vm.startTranscript()
        settle()
        assertEquals(emptyList(), kept)
    }
}
