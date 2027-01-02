package dev.pooltime.core

import androidx.lifecycle.ViewModelStore
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.net.ServerTrust
import dev.pooltime.core.net.fleetHttpEngine
import dev.pooltime.core.notify.Notifier
import dev.pooltime.core.notify.WaitingAlert
import dev.pooltime.core.notify.WaitingNotifications
import dev.pooltime.core.outbox.Delivery
import dev.pooltime.core.outbox.DialogAnswer
import dev.pooltime.core.outbox.OutMessage
import dev.pooltime.core.outbox.OutState
import dev.pooltime.core.outbox.Outbox
import dev.pooltime.core.outbox.PLAN_APPROVED
import dev.pooltime.core.outbox.stuck
import dev.pooltime.core.prompt.PromptStep
import dev.pooltime.core.prompt.Prompts
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.FleetApiFactory
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.sessions.asks
import dev.pooltime.core.sessions.byItsBoard
import dev.pooltime.core.sessions.needsInput
import dev.pooltime.core.sessions.stateGroup
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.transcript.Item
import dev.pooltime.core.transcript.questionsOf
import dev.pooltime.core.vm.SessionDetailViewModel
import java.io.BufferedReader
import java.io.File
import java.net.Socket
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicInteger
import kotlin.coroutines.CoroutineContext
import kotlin.random.Random
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.time.Duration
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlin.time.TimeSource
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.MainCoroutineDispatcher
import kotlinx.coroutines.Runnable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.cancel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.setMain
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.boolean
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray

/**
 * The app's own code against a real fleet server and made-up sessions (`tests/it/state_sync`), in
 * random sequences: whatever happened on the way, once all is quiet the phone shows what the server
 * has, and what was written here is there once. Each failure names its seed.
 *
 * It needs the server's test program, so it runs only where `POOLTIME_STATE_SYNC_RIG` has its path:
 *
 *     cargo test --test it --no-run     # prints the path
 *     POOLTIME_STATE_SYNC_RIG=... ./gradlew :core:testAndroidHostTest --tests '*StateSyncTest*'
 *
 * `POOLTIME_STATE_SYNC_SEEDS` is a list (`3,7`) or a range (`1-50`); `POOLTIME_STATE_SYNC_MOVES=1`
 * moves the open session too. `POOLTIME_STATE_SYNC_REPORT` names a file that gets each failed seed
 * as it happens, for the nightly run (`.github/workflows/state-sync.yml`), which opens an issue from it.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class StateSyncTest {
    private val rig = System.getenv("POOLTIME_STATE_SYNC_RIG")

    @Test
    fun whatever_happens_the_phone_ends_up_with_what_the_server_has() = withRig { port ->
        val spec = System.getenv("POOLTIME_STATE_SYNC_SEEDS") ?: "1-12"
        val seeds = spec.split(",").flatMap { p -> p.split("-").map { it.trim().toLong() }.let { it.first()..it.last() } }
        val atOnce = Semaphore(6)
        val report = System.getenv("POOLTIME_STATE_SYNC_REPORT")?.let(::File)
        fun tell(text: String) = synchronized(seeds) { report?.appendText(text + "\n") }
        val again = AtomicInteger()
        val failed = coroutineScope {
            seeds.map { seed ->
                async(Dispatchers.IO) {
                    atOnce.withPermit {
                        val first = once(port, seed) ?: return@withPermit null
                        tell("FAILED $seed\n$first")
                        // It depends on timing, so the same seed may well pass: once more says which.
                        val second = if (again.incrementAndGet() <= AGAIN) runCatching { once(port, seed) } else null
                        val verdict = when {
                            second == null -> "was not run again"
                            second.isFailure -> "could not be run again"
                            second.getOrNull() == null -> "did not fail again"
                            else -> "failed again"
                        }
                        tell("AGAIN $seed $verdict\n${second?.getOrNull().orEmpty()}")
                        "seed $seed ($verdict)\n$first"
                    }
                }
            }.awaitAll().filterNotNull()
        }
        tell("RAN ${seeds.size}")
        assertEquals("", failed.joinToString("\n\n"), "${failed.size} of ${seeds.size} seeds")
    }

    /** What the sequence of [seed] found wrong, with its log; null: nothing. */
    private suspend fun once(port: Int, seed: Long): String? = Phone(port, seed).use { p ->
        runCatching { p.live() }.onFailure { p.wrong += "stopped: ${it.stackTraceToString().take(600)}" }
        if (p.wrong.isEmpty()) null else "  ${p.wrong.joinToString("\n  ")}\n  --\n  ${p.log.joinToString("\n  ")}"
    }

    /** A machine that goes on telling of a question that is over must not hold the owner's words back. */
    @Test
    fun a_question_that_is_over_holds_nothing_back() = withRig { port ->
        Phone(port, 0).use { p ->
            p.open("s1")
            p.rig("finish", "s" to "s1")
            p.rig("stale_hook", "s" to "s1", "on" to true)
            delay(1_500)
            p.say("Are you there?")
            delay(8_000)
            assertEquals(1, p.given("Are you there?"), "the session has it; the phone says ${p.deliveries()}")
        }
    }

    /** A conversation opened while its session is between two machines loads once it is there. */
    @Test
    fun a_conversation_opened_during_a_move_loads_after_it() = withRig { port ->
        Phone(port, 0).use { p ->
            p.rig("finish", "s" to "s1")
            delay(1_000)
            p.rig("move", "s" to "s1", "to" to "two", "gap_ms" to 3_000)
            delay(200)
            p.open("s1")
            delay(3_000)
            p.settle("after the move", 40.seconds)
            println("its screen: unsupported ${p.unsupported()}")
            assertEquals(emptyList(), p.wrong)
        }
    }

    /** Words kept while a machine was away go to it once it is back, and not into a question that it asked meanwhile. */
    @Test
    fun words_kept_for_a_machine_that_was_away_answer_no_question() = withRig { port ->
        // Whether its poll or its report comes first is chance.
        val given = coroutineScope {
            (1L..10L).map { n ->
                async(Dispatchers.IO) {
                    Phone(port, n).use { p ->
                        p.open("s1")
                        p.rig("finish", "s" to "s1")
                        delay(1_000)
                        p.rig("silent", "m" to "one", "on" to true)
                        p.rig("ask", "s" to "s1", "n" to 1, "hook" to true, "written" to false)
                        delay(4_000)
                        p.say("One more thing")
                        delay(1_000 + n * 100)
                        p.rig("silent", "m" to "one", "on" to false)
                        delay(5_000)
                        p.truth()["sessions"]!!.jsonObject["s1"]!!.jsonObject["at"]!!.jsonPrimitive.content
                    }
                }
            }.awaitAll()
        }
        assertEquals(List(10) { "question" }, given, "what it is at: its question stands")
    }

    /** A question that comes right after an answer from here shows, also when nothing else changes in the fleet. */
    @Test
    fun a_question_right_after_a_reply_shows() = withRig { port ->
        for (quiet in listOf(false, true)) Phone(port, 0).use { p ->
            p.rig("quiet", "on" to quiet)
            p.open("s1")
            p.rig("finish", "s" to "s1")
            delay(1_000)
            p.say("Go on")
            delay(1_500)
            p.rig("ask", "s" to "s1", "n" to 1, "hook" to true, "written" to true)
            p.settle("quiet: $quiet", 20.seconds)
            println("quiet $quiet: ${p.log.last()}")
            assertEquals(emptyList(), p.wrong)
        }
    }

    /** Two messages in a row: the second waits for a dialog of several questions that came between them, which takes no text. */
    @Test
    fun a_second_message_waits_for_the_questions_that_came_after_the_first() = withRig { port ->
        val at = listOf(true, false).associateWith { hook ->
            Phone(port, 0).use { p ->
                p.open("s1")
                p.rig("finish", "s" to "s1")
                delay(1_000)
                p.say("Go on")
                delay(800)
                p.rig("ask", "s" to "s1", "n" to 2, "hook" to hook, "written" to false)
                delay(1_200)
                p.say("And one more thing")
                delay(2_000)
                p.truth()["sessions"]!!.jsonObject["s1"]!!.jsonObject["at"]!!.jsonPrimitive.content
            }
        }
        assertEquals(mapOf(true to "question", false to "question"), at, "what it is at, with a hook beside the question and without")
    }

    /** The open conversation of a session that moved goes on, and nothing is doubled. */
    @Test
    fun an_open_conversation_goes_on_after_a_move() = withRig { port ->
        for (gap in listOf(100, 1_500, 7_000)) Phone(port, 0).use { p ->
            p.open("s1")
            p.rig("finish", "s" to "s1")
            delay(1_000)
            val to = p.machines.first { it != p.truth()["sessions"]!!.jsonObject["s1"]!!.jsonObject["machine"]!!.jsonPrimitive.content }
            p.rig("move", "s" to "s1", "to" to to, "gap_ms" to gap)
            delay(gap + 1_000L)
            p.say("Go on, $gap")
            p.settle("after a move of $gap ms")
            assertEquals(emptyList(), p.wrong)
        }
    }

    private fun withRig(block: suspend (Int) -> Unit) {
        val bin = rig ?: return println("skipped: POOLTIME_STATE_SYNC_RIG is not set")
        val server = ProcessBuilder(bin, "state_sync::rig::serve", "--exact", "--ignored", "--nocapture")
            .redirectErrorStream(true).start()
        val main = MainThread()
        Dispatchers.setMain(main)
        try {
            val out = server.inputStream.bufferedReader()
            val port = generateSequence(out::readLine).first { it.startsWith("STATE SYNC RIG ") }.substringAfterLast(' ').toInt()
            Thread { while (out.readLine() != null) Unit }.apply { isDaemon = true }.start()
            runBlocking { block(port) }
        } finally {
            server.outputStream.close()
            if (!server.waitFor(10, java.util.concurrent.TimeUnit.SECONDS)) server.destroyForcibly()
            Dispatchers.resetMain()
            main.end()
        }
    }

    /** As a phone's main thread: what it resumes itself runs at once. */
    private class MainThread : MainCoroutineDispatcher() {
        private lateinit var thread: Thread
        private val run = Executors.newSingleThreadExecutor { r -> Thread(r, "main").also { it.isDaemon = true; thread = it } }
        override val immediate = object : MainCoroutineDispatcher() {
            override val immediate get() = this
            override fun isDispatchNeeded(context: CoroutineContext) = Thread.currentThread() !== thread
            override fun dispatch(context: CoroutineContext, block: Runnable) = run.execute(block)
        }

        init {
            run.submit {}.get()
        }

        override fun dispatch(context: CoroutineContext, block: Runnable) = run.execute(block)
        fun end() = run.shutdownNow()
    }

    private class Shade : Notifier {
        val now = MutableStateFlow(emptySet<String>())
        override fun waiting(alert: WaitingAlert) { now.value += alert.sessionId }
        override fun clear(sessionId: String) { now.value -= sessionId }
        override fun clearAllBut(waiting: Set<String>) { now.value = now.value intersect waiting }
        override fun clearFinished() = Unit
    }

    /**
     * What was sent here: words of the owner's ([card] null), or the answer to a card. [shown]: the dialog that the app
     * sends such words into on purpose, if the open conversation had one then. [unaware]: the phone may not have known what
     * the session was at when the words got there.
     */
    private class Sent(val id: String, val text: String, val session: String, val card: String?, val at: Long, val shown: String?, var unaware: Boolean)

    /** A question of [questions] parts that a session opened, as the dialog [call]. */
    private class Question(val session: String, val call: String, val questions: Int)

    /** One phone and the fleet it follows. */
    private class Phone(port: Int, private val seed: Long) : AutoCloseable {
        val machines = listOf("one", "two")
        val sessions = listOf("s1", "s2", "s3")
        val log = mutableListOf<String>()
        val wrong = mutableListOf<String>()
        private val began = TimeSource.Monotonic.markNow()
        private val random = Random(seed)
        private val socket = Socket("127.0.0.1", port)
        private val from: BufferedReader = socket.getInputStream().bufferedReader()
        private val movesOpen = System.getenv("POOLTIME_STATE_SYNC_MOVES") == "1"

        private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
        private val shade = Shade()
        private val foreground = MutableStateFlow(true)
        private val sent = mutableListOf<Sent>()

        /** The questions that did open, in order: a step for a session that wasn't free opens none. */
        private val questions = mutableListOf<Question>()

        /** The phone's connection hangs, the machines that say nothing, and when the last of that ended. */
        private var hangs = false
        private val silent = mutableSetOf<String>()
        private var heardAgain = -CROSSES

        /** When each session began to ask, by its name: what is written in that very moment can't know of it. */
        private val asked = mutableListOf<Pair<String, Long>>()
        private var store = ViewModelStore()
        private var vm: SessionDetailViewModel? = null
        private var opened: String? = null

        private val connection: ConnectionRepository
        private val repo: SessionsRepository
        private val drafts: DraftStore
        private val outbox: Outbox
        private val prompts: Prompts
        private val notes: WaitingNotifications

        init {
            val said = tell(buildJsonObject {
                putJsonArray("machines") { machines.forEach { add(JsonPrimitive(it)) } }
                putJsonArray("sessions") { sessions.forEach { add(JsonPrimitive(it)) } }
            })
            fun of(k: String) = said[k]!!.jsonPrimitive.content
            val creds = Credentials(of("url"), of("fingerprint"), of("token"), "phone", "view")
            connection = ConnectionRepository(
                CredentialStore(MemoryStore()).apply { save(creds) },
                FleetApiFactory { server, trust: ServerTrust, token -> FleetApi(fleetHttpEngine(trust), server, token) },
            )
            repo = SessionsRepository(connection, scope, 200.milliseconds, 2.seconds)
            drafts = DraftStore(testDriver(), scope)
            outbox = runBlocking(Dispatchers.Main) { Outbox(drafts.driver, repo, scope) }
            prompts = Prompts(repo.state, { connection.api() }, drafts, scope)
            notes = WaitingNotifications(repo.state, { true }, shade, scope, foreground)
            runBlocking(Dispatchers.Main) {
                notes.start()
                repo.start()
            }
        }

        private fun note(what: String) { log += "${began.elapsedNow().inWholeMilliseconds} $what" }

        private fun tell(ask: JsonObject): JsonObject {
            socket.getOutputStream().write("$ask\n".toByteArray())
            return FleetJson.parseToJsonElement(from.readLine() ?: error("the rig is gone")).jsonObject
        }

        suspend fun rig(what: String, vararg with: Pair<String, Any>): JsonObject = withContext(Dispatchers.IO) {
            if (what == "ask" || what == "plan") asked += with.first().second.toString() to began.elapsedNow().inWholeMilliseconds
            hears(what, with.toMap())
            if (what != "truth") note("$what ${with.joinToString(" ") { "${it.first}=${it.second}" }}")
            val said = tell(buildJsonObject {
                put("do", what)
                for ((k, v) in with) put(k, when (v) { is Boolean -> JsonPrimitive(v); is Number -> JsonPrimitive(v); else -> JsonPrimitive(v.toString()) })
            })
            if (what == "ask") with.toMap().let { w ->
                said["call"]?.jsonPrimitive?.contentOrNull?.let { questions += Question(w["s"].toString(), it, w["n"] as Int) }
            }
            said
        }

        suspend fun truth() = rig("truth")

        /** What the step [what] does to what the phone knows. */
        private fun hears(what: String, with: Map<String, Any>) {
            val behind = hangs || silent.isNotEmpty()
            when (what) {
                "net" -> if (with["mode"] != "cut") hangs = with["mode"] == "stall"
                "silent" -> with["m"].toString().let { if (with["on"] == true) silent += it else silent -= it }
            }
            if (behind && !hangs && silent.isEmpty()) heardAgain = began.elapsedNow().inWholeMilliseconds
            val lost = what == "server_restarts" || (what == "net" && with["mode"] in listOf("stall", "cut", "down")) || (what == "silent" && with["on"] == true)
            if (!lost) return
            // What is on its way gets there later, or again. What is held back for a question is not on its way.
            val onTheirWay = outbox.messages.value.filter { it.state != OutState.Taken && !it.waited && !it.refused }.mapTo(HashSet()) { it.id }
            for (s in sent) if (s.id in onTheirWay) s.unaware = true
        }

        private suspend fun <T> main(block: suspend () -> T): T = withContext(Dispatchers.Main) { block() }

        suspend fun open(id: String) = main {
            leave()
            note("PHONE opens $id")
            opened = id
            notes.viewing = id
            prompts.watch(id)
            vm = SessionDetailViewModel(id, repo, connection, drafts, outbox = outbox).also {
                store.put("s", it)
                if (foreground.value) it.startTranscript()
            }
        }

        private fun leave() {
            opened?.let { prompts.unwatch(it) }
            vm?.stopTranscript()
            store.clear()
            notes.viewing = null
            vm = null
            opened = null
        }

        private suspend fun show(on: Boolean) = main {
            if (foreground.value == on) return@main
            note(if (on) "PHONE back" else "PHONE away")
            foreground.value = on
            if (on) { repo.start(); vm?.startTranscript() } else { vm?.stopTranscript(); repo.stop() }
        }

        /** The open conversation, if the app is in front: nothing is typed or tapped on a screen that nobody sees. */
        private fun screen() = vm.takeIf { foreground.value }

        /** What [block] put in the outbox. */
        private fun sending(block: () -> Unit) {
            val before = outbox.messages.value.mapTo(HashSet()) { it.id }
            // What the screen has of its session, which is what the app goes by; it stays while the list has none.
            val seen = vm?.ui?.value?.session
            // Words go into a question on purpose only without a hook and where it takes words at all (`heldByQuestion`).
            val into = seen?.dialog?.takeIf { seen.dialogHook == null && vm?.transcript?.value?.takesNoText != true }
            block()
            for (m in outbox.messages.value.filter { it.id !in before }) {
                val now = began.elapsedNow().inWholeMilliseconds
                sent += Sent(m.id, m.text, m.session, m.card, now, into, hangs || seen?.machine in silent || now - heardAgain < CROSSES)
                note("PHONE sends '${m.text}' to ${m.session}${m.card?.let { " for $it" }.orEmpty()}")
            }
        }

        suspend fun say(text: String) = main {
            val v = screen() ?: return@main
            v.setReply(text)
            sending(v::sendReply)
        }

        /** Answer the card on screen, if there is one. */
        private suspend fun answer(word: String) = main {
            val v = screen() ?: return@main
            val t = v.transcript.value
            val (q, plan) = t.question to t.plan
            when {
                q != null && !t.onlyInSession -> {
                    val all = questionsOf(q.input).map { DialogAnswer(it.question, emptyList(), word) }
                    // Several without a hook go in as one text, which the made-up sessions don't take as Claude Code does.
                    if (all.size > 1 && v.ui.value.session?.dialogHook != q.id) return@main
                    sending { v.answer(q, all.joinToString("\n") { if (all.size == 1) word else "${it.question}: $word" }, all) }
                }
                plan != null -> sending { v.answer(plan, PLAN_APPROVED) }
            }
        }

        private suspend fun allow() {
            val id = opened?.takeIf { foreground.value } ?: return
            val x = main { prompts.of(id).value.first?.also { prompts.shown(id, it.id, it.digest, this); prompts.saw(id, it.id, it.digest, listOf(1L), listOf(1L)) } } ?: return
            delay(600)
            main { if (prompts.allow(id, x.id, x.digest)) note("PHONE allows ${x.id}") }
            main { prompts.hidden(id, this) }
        }

        private fun any() = sessions.random(random)

        private suspend fun step(n: Int) {
            val s = any()
            val at = opened
            when (random.nextInt(100)) {
                in 0..13 -> rig("ask", "s" to s, "n" to random.nextInt(1, 3), "hook" to random.nextBoolean(), "written" to random.nextBoolean())
                in 14..17 -> rig("plan", "s" to s)
                in 18..22 -> rig("prompt", "s" to s)
                in 23..30 -> rig("answer_there", "s" to s)
                in 31..33 -> rig("interrupt", "s" to s)
                in 34..39 -> rig("finish", "s" to s)
                in 40..44 -> rig("work", "s" to s)
                in 45..46 -> rig("stop", "s" to s)
                in 47..48 -> rig("schedule", "s" to s, "on" to random.nextBoolean())
                in 49..51 -> if (s != at || movesOpen) rig("move", "s" to s, "to" to machines.random(random), "gap_ms" to listOf(50, 800, 6_000).random(random))
                in 52..54 -> rig("silent", "m" to machines.random(random), "on" to random.nextBoolean())
                in 55..56 -> rig("lose_result", "m" to machines.random(random))
                57 -> rig("server_restarts")
                in 58..60 -> rig("net", "mode" to "cut")
                in 61..62 -> rig("net", "mode" to listOf("down", "stall").random(random))
                in 63..66 -> rig("net", "mode" to "up")
                in 67..71 -> open(any())
                72 -> main { note("PHONE leaves"); leave() }
                in 73..74 -> show(false)
                in 75..77 -> show(true)
                in 78..88 -> say("words $seed.$n")
                in 89..94 -> answer("picked $seed.$n")
                in 95..97 -> allow()
                else -> rig("says", "s" to s)
            }
        }

        suspend fun live() {
            open(any())
            delay(500)
            for (round in 0 until ROUNDS) {
                for (i in 0 until STEPS) {
                    step(round * STEPS + i)
                    delay(listOf(0L, 30L, 120L, 400L, 1_200L).random(random))
                }
                rig("net", "mode" to "up")
                for (m in machines) rig("silent", "m" to m, "on" to false)
                show(true)
                // A move that is under way ends by itself.
                settle("round $round")
                if (wrong.isNotEmpty()) return
            }
            // Nothing stands in the way of a message any more.
            for (s in sessions) {
                rig("answer_there", "s" to s)
                open(s)
                settle("the end, $s")
                if (wrong.isNotEmpty()) return
            }
            val left = main { outbox.messages.value.filter { it.state == OutState.Waiting || it.state == OutState.Sending } }
            for (m in left) wrong += "'${m.text}' never went to ${m.session}: ${m.state} ${m.why}"
        }

        /** Until the phone shows what is true, or [SETTLE] is over. */
        suspend fun settle(whenIs: String, within: Duration = SETTLE) {
            note("settle: $whenIs")
            val since = TimeSource.Monotonic.markNow()
            var last = listOf("not looked")
            while (since.elapsedNow() < within) {
                delay(250)
                last = differs()
                if (last.isNotEmpty()) continue
                delay(400)
                last = differs()
                if (last.isEmpty()) return note("settled in ${since.elapsedNow().inWholeMilliseconds} ms")
            }
            wrong += last.map { "$whenIs: $it" }
        }

        fun unsupported() = vm?.transcript?.value?.unsupported

        fun deliveries(): Map<String, Delivery> = vm?.transcript?.value?.items.orEmpty().filterIsInstance<Item.UserText>()
            .mapNotNull { i -> i.kept?.let { i.text to it.delivery } }.toMap()

        suspend fun given(text: String): Int = truth()["sessions"]!!.jsonObject.values.sumOf { s ->
            s.jsonObject["given"]!!.jsonArray.count { it.jsonObject["text"]!!.jsonPrimitive.content == text }
        }

        private suspend fun differs(): List<String> {
            val truth = truth()
            return main { compare(truth) }
        }

        private fun compare(truth: JsonObject): List<String> {
            val out = mutableListOf<String>()
            val st = repo.state.value
            if (st.link != Link.Live) out += "the list's link is ${st.link}"
            val theirs = FleetJson.decodeFromJsonElement(Snapshot.serializer(), truth["snapshot"]!!)
            val want = theirs.sessions.map(::byItsBoard).associateBy { it.sessionId }
            val have = st.snapshot?.sessions.orEmpty().associateBy { it.sessionId }
            for (id in want.keys + have.keys) if (want[id] != have[id]) out += "the list has $id as ${unlike(have[id], want[id])}, the server as ${unlike(want[id], have[id])}"
            val groups = truth["groups"]!!.jsonObject
            for ((id, s) in have) {
                val g = groups[id]?.jsonPrimitive?.content
                if (!stateGroup(s).title.equals(g, ignoreCase = true)) out += "$id is under ${stateGroup(s).title}, in the terminal view under $g"
            }
            val world = truth["sessions"]!!.jsonObject
            for ((id, w) in world) world(id, w.jsonObject, want[id], out)
            val over = shade.now.value.filter { id -> want[id]?.let(::needsInput) != true }
            if (over.isNotEmpty()) out += "notifications of $over, which wait for nobody"
            messages(world, out)
            return out
        }

        /** What [a] says otherwise than [b]. */
        private fun unlike(a: FleetSession?, b: FleetSession?): Map<String, JsonElement>? {
            fun of(s: FleetSession?) = s?.let { FleetJson.encodeToJsonElement(FleetSession.serializer(), it).jsonObject }.orEmpty()
            return a?.let { of(a).filter { (k, v) -> of(b)[k] != v } }
        }

        /** Session [id] as it is, [w], at the server and on screen. */
        private fun world(id: String, w: JsonObject, listed: FleetSession?, out: MutableList<String>) {
            fun of(k: String) = w[k]?.jsonPrimitive?.contentOrNull
            if (w["away"]!!.jsonPrimitive.boolean) { out += "$id is on its way"; return }
            if (listed == null) { out += "the server doesn't list $id"; return }
            val at = of("at")
            val waits = at == "question" || at == "plan" || at == "prompt"
            if (waits != asks(listed)) out += "$id is at $at, the server has it as ${listed.state}"
            val v = vm?.takeIf { opened == id } ?: return
            val t = v.transcript.value
            val texts = w["texts"]!!.jsonArray.map { it.jsonPrimitive.content }
            val shown = t.items.mapNotNull { i -> when (i) { is Item.UserText -> i.text.takeIf { !i.pending }; is Item.AssistantText -> i.text; else -> null } }
            if (shown != texts.takeLast(shown.size) || shown.isEmpty()) {
                // From the first row, counted from the end, at which they differ.
                val same = shown.asReversed().zip(texts.asReversed()).takeWhile { (a, b) -> a == b }.size
                out += "the conversation of $id is ${shown.dropLast(same).takeLast(3)} + $same rows the same at the end, " +
                    "really ${texts.dropLast(same).takeLast(3)} + those (${shown.size} of ${texts.size} rows, ${t.link})"
            }
            val call = of("call")
            val answering = outbox.messages.value.any { it.session == id && it.card == call && it.state != OutState.Refused }
            if (!answering) {
                val q = call.takeIf { at == "question" }
                val p = call.takeIf { at == "plan" }
                if (t.question?.id != q) out += "$id asks $q, its screen has the card of ${t.question?.id}"
                if (t.plan?.id != p) out += "$id has the plan $p open, its screen ${t.plan?.id}"
            }
            val pr = prompts.of(id).value
            val open = pr.items.filter { it.step == PromptStep.Open }.map { it.id }
            if (open != listOfNotNull(call.takeIf { at == "prompt" })) out += "$id is at prompt ${call.takeIf { at == "prompt" }}, its screen has ${pr.items}"
        }

        private fun messages(world: JsonObject, out: MutableList<String>) {
            for (s in sent) {
                val given = world.values.flatMap { it.jsonObject["given"]!!.jsonArray }.map { it.jsonObject }
                    .filter { it["send_id"]?.jsonPrimitive?.contentOrNull == s.id || it["text"]!!.jsonPrimitive.content == s.text }
                // Two approvals of plans read the same.
                if (s.text == PLAN_APPROVED) continue
                if (given.size > 1) out += "'${s.text}' was delivered ${given.size} times"
                val kept = outbox.messages.value.filter { it.text == s.text }
                if (given.isEmpty() && kept.isEmpty()) out += "'${s.text}' is lost: ${s.session} doesn't have it, and the phone says nothing"
                val met = given.firstOrNull()?.takeIf { s.card == null }?.get("dialog")?.jsonPrimitive?.contentOrNull
                if (met != null && !mayHaveMet(s, met)) out += "'${s.text}', a message, answered question $met"
                for (m in kept) {
                    val at = world[m.session]?.jsonObject ?: continue
                    val open = at["call"]?.jsonPrimitive?.contentOrNull
                    if (m.state == OutState.Sending) out += "'${s.text}' is still being sent"
                    if (m.state == OutState.Waiting && open == null) out += "'${s.text}' is held back, and ${m.session} asks nothing (${m.why})"
                    // One that may be there already waits for the open question too, and its conversation tells.
                    if (given.isNotEmpty() && m.state != OutState.Taken && !(m.state == OutState.Waiting && open != null) && !knownOver(s, m)) out += "'${s.text}' was delivered, the phone has it as ${m.state} ${m.why}"
                }
            }
            for ((text, d) in deliveries()) {
                // Words that rightly met a question are its answer, and no message of the conversation.
                if (d == Delivery.NotSeen && !isAnswer(text, world)) out += "'$text' is shown as $d (${d.stuck})"
            }
        }

        private fun isAnswer(text: String, world: JsonObject): Boolean {
            val s = sent.firstOrNull { it.text == text && it.card == null } ?: return false
            return world.values.flatMap { it.jsonObject["given"]!!.jsonArray }.map { it.jsonObject }
                .filter { it["text"]!!.jsonPrimitive.content == text }
                .any { g -> g["dialog"]?.jsonPrimitive?.contentOrNull?.let { mayHaveMet(s, it) } == true }
        }

        /**
         * A known fault, #998: an answer that arrived, to a question not yet written down, is taken for refused when a
         * later question reads the same, as made-up ones of as many questions do. Take this out with the mend.
         */
        private fun knownOver(s: Sent, m: OutMessage): Boolean {
            if (s.card?.startsWith("unwritten:") != true || m.state != OutState.Refused || m.why != Outbox.OVER) return false
            val mine = questions.indexOfFirst { it.call == s.card }.takeIf { it >= 0 } ?: return false
            return questions.drop(mine + 1).any { it.session == s.session && it.questions == questions[mine].questions }
        }

        /** Whether words [s], no answer to a card, may have become the answer to [question]. */
        private fun mayHaveMet(s: Sent, question: String) =
            // Its session began to ask in the very moment they were sent.
            asked.any { (session, at) -> session == s.session && s.at - at in -CROSSES..CROSSES } ||
                // The owner wrote them at this question: the app sends such words on purpose.
                s.shown == question ||
                // A known fault, #946: words that can't know of a question don't say that they answer none.
                // Take this line out with the mend.
                s.unaware

        override fun close() {
            runBlocking(Dispatchers.Main) {
                leave()
                repo.stop()
                scope.cancel()
                connection.leave()
            }
            socket.close()
        }
    }

    private companion object {
        /** So many failed seeds run once more, not every one when all is broken. */
        const val AGAIN = 10

        const val ROUNDS = 2
        const val STEPS = 30

        /** So long a question needs to the phone, or words to the session (ms). */
        const val CROSSES = 1_000L

        /** A connection that hangs is given up after 45 s. */
        val SETTLE = 75.seconds
    }
}
