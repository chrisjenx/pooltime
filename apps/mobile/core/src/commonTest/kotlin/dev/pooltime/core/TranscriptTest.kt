package dev.pooltime.core

import dev.pooltime.core.fixtures.Fixtures
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.TranscriptPage
import dev.pooltime.core.proto.TranscriptPush
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.TranscriptRepository
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.transcript.DiffOp
import dev.pooltime.core.transcript.Item
import dev.pooltime.core.transcript.ToolKind
import dev.pooltime.core.transcript.answerText
import dev.pooltime.core.transcript.buildItems
import dev.pooltime.core.transcript.editsOf
import dev.pooltime.core.transcript.fileLinks
import dev.pooltime.core.transcript.lineDiff
import dev.pooltime.core.transcript.openPlan
import dev.pooltime.core.transcript.openQuestion
import dev.pooltime.core.transcript.questionsOf
import dev.pooltime.core.transcript.todosOf
import io.ktor.client.engine.mock.respond
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import io.ktor.utils.io.ByteReadChannel
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import dev.pooltime.core.repo.TranscriptCache
import dev.pooltime.core.store.MemoryFileCache
import dev.pooltime.core.proto.TranscriptEntry
import dev.pooltime.core.proto.Block
import kotlinx.coroutines.delay
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlin.test.assertFalse
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class TranscriptTest {
    private val page = FleetJson.decodeFromString(TranscriptPage.serializer(), Fixtures.transcriptPageJson)
    private val items = buildItems(page.entries)
    private fun tool(kind: ToolKind) = items.filterIsInstance<Item.Tool>().first { it.call.kind == kind }.call

    @Test
    fun theRustFixtureBecomesRowsWithResultsPaired() {
        assertTrue(page.before == null && page.after > 0)
        val first = items.first()
        assertIs<Item.UserText>(first)
        assertEquals("Fix the login redirect and add a test", first.text)
        assertTrue(items.any { it is Item.Thinking })
        assertTrue(items.any { it is Item.AssistantText && it.text.contains("**redirect handler**") })
        for (k in listOf(ToolKind.Bash, ToolKind.Read, ToolKind.Edit, ToolKind.Write, ToolKind.Grep, ToolKind.Glob, ToolKind.WebFetch, ToolKind.WebSearch, ToolKind.TodoWrite, ToolKind.Agent, ToolKind.AskUserQuestion, ToolKind.ExitPlanMode, ToolKind.Mcp)) {
            assertNotNull(items.filterIsInstance<Item.Tool>().firstOrNull { it.call.kind == k }, "$k")
        }
        val bash = tool(ToolKind.Bash)
        assertEquals("Run the auth tests", bash.summary)
        assertEquals("test result: ok. 12 passed", bash.result!!.text)
        assertEquals("a0000000000000001", tool(ToolKind.Agent).result!!.agentId)
        assertEquals("lookup", tool(ToolKind.Mcp).shortName)
        // Tool results don't get rows of their own; keys are unique.
        assertEquals(items.size, items.map { it.key }.toSet().size)
        // The failed curl is an error and its token is masked.
        val failed = items.filterIsInstance<Item.Tool>().first { it.call.id == "toolu_fail" }.call
        assertTrue(failed.result!!.isError)
        assertFalse(failed.str("command").contains("abcdef123456"))
        // The pasted image is counted, not sent.
        assertTrue(items.any { it is Item.UserText && it.images == 1 && it.text == "This is what I see" })
    }

    @Test
    fun openQuestionAndPlanAreFoundAndAnswered() {
        val q = assertNotNull(openQuestion(items))
        val questions = questionsOf(q.input)
        assertEquals("Which redirect should win?", questions.single().question)
        assertTrue(questions.single().options.first().recommended)
        assertEquals("The next parameter (Recommended)", answerText(questions, mapOf(0 to setOf("The next parameter (Recommended)")), emptyMap()))
        assertEquals("The home page, only on logout", answerText(questions, mapOf(0 to setOf("The home page")), mapOf(0 to "only on logout")))
        assertEquals("1. Keep `next`\n2. Add a test", assertNotNull(openPlan(items)).str("plan"))
    }

    @Test
    fun todosAndEditsReadTheirInput() {
        val todos = todosOf(tool(ToolKind.TodoWrite).input)
        assertEquals(listOf("completed", "in_progress"), todos.map { it.status })
        assertEquals("1/2 done", tool(ToolKind.TodoWrite).summary)
        val (old, new) = editsOf(tool(ToolKind.Edit)).single()
        val diff = lineDiff(old, new)
        assertEquals(listOf(DiffOp.Del, DiffOp.Add), diff.map { it.op })
        assertEquals(DiffOp.Add, lineDiff("", "a\nb").first().op)
        assertEquals(listOf(DiffOp.Same, DiffOp.Del, DiffOp.Add, DiffOp.Same), lineDiff("a\nb\nc", "a\nx\nc").map { it.op })
    }

    @Test
    fun fileLinksFindPathsButNotUrls() {
        val links = fileLinks("See /Users/me/src/app/shot.png and file:///tmp/report.html, src/a.rs, not https://example.com/x.png").map { it.second }
        assertEquals(listOf("/Users/me/src/app/shot.png", "/tmp/report.html", "src/a.rs"), links)
    }

    @Test
    fun aSubagentPushCarriesItsAgentId() {
        val push = FleetJson.decodeFromString(TranscriptPush.serializer(), Fixtures.transcriptPushJson)
        assertTrue(push.entries.isNotEmpty() && push.entries.all { it.agentId == "a0000000000000001" })
    }

    private val creds = Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")

    private fun sse(vararg events: Pair<String, String>) = ByteReadChannel(events.joinToString("") { (e, d) -> "event: $e\ndata: $d\n\n" })

    @Test
    fun followsHistoryThenBatchesAndResumesAfterADrop() = runTest {
        val urls = mutableListOf<String>()
        val entry = { uuid: String, agent: String? ->
            """{"uuid":"$uuid","role":"assistant","agent_id":${agent?.let { "\"$it\"" } ?: "null"},"blocks":[{"type":"text","text":"$uuid"}]}"""
        }
        val engine = testEngine(testScheduler) { req ->
            urls += req.url.toString()
            when (urls.size) {
                1 -> respond(
                    sse(
                        "history" to """{"entries":[${entry("e1", null)}],"before":10,"after":100}""",
                        "entries" to """{"entries":[${entry("e2", null)},${entry("s1", "ag")}],"after":200}""",
                    ),
                    HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "text/event-stream"),
                )
                // The resumed stream repeats e2 (dedupe) and adds e3.
                2 -> respond(
                    sse(
                        "history" to """{"entries":[${entry("e2", null)}],"after":200}""",
                        "entries" to """{"entries":[${entry("e3", null)}],"after":300}""",
                    ),
                    HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "text/event-stream"),
                )
                else -> respond("""{"error":"this agent does not know that command"}""", HttpStatusCode.Conflict)
            }
        }
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(store) { s, _, t -> FleetApi(engine, s, t) }
        val repo = TranscriptRepository(conn, "s-1", backgroundScope, io = StandardTestDispatcher(testScheduler))
        repo.start()
        runCurrent()
        assertEquals(listOf("e1", "e2"), repo.state.value.entries.map { it.uuid })
        assertEquals(listOf("s1"), repo.state.value.subagents["ag"]!!.map { it.uuid })
        assertEquals(10L, repo.state.value.before)
        assertIs<Link.Live>(repo.state.value.link, "a stream the server ended is taken up quietly")
        advanceTimeBy(201)
        runCurrent()
        assertTrue(urls[1].endsWith("/sessions/s-1/transcript?after=200"), urls[1])
        assertEquals(listOf("e1", "e2", "e3"), repo.state.value.entries.map { it.uuid })
        assertEquals(10L, repo.state.value.before, "a resume keeps the loaded history")
        // A 409 (old agent) ends following for good.
        advanceTimeBy(201)
        runCurrent()
        assertTrue(repo.state.value.unsupported)
        assertNull(null)
    }

    @Test
    fun theCachedCopyShowsAtOnceAndTheServersHistoryReplacesIt() = runTest {
        val files = MemoryFileCache()
        val cache = TranscriptCache(files) { 1L }
        val old = (1..3).map { TranscriptEntry(offset = it * 10L, uuid = "c$it", role = "assistant", blocks = listOf(Block(type = Block.TEXT, text = "cached $it"))) }
        cache.save("s-1", old, before = 5)
        val engine = testEngine(testScheduler) {
            delay(2_000) // a slow first answer (a big transcript on a busy machine)
            respond(
                sse("history" to """{"entries":[{"uuid":"n1","role":"assistant","blocks":[{"type":"text","text":"fresh"}]}],"before":40,"after":100}"""),
                HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "text/event-stream"),
            )
        }
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(store) { s, _, t -> FleetApi(engine, s, t) }
        val repo = TranscriptRepository(conn, "s-1", backgroundScope, cache = cache, io = StandardTestDispatcher(testScheduler))
        repo.start()
        runCurrent()
        // Shown before the server answers.
        assertTrue(repo.state.value.loaded && repo.state.value.cached)
        assertEquals(listOf("c1", "c2", "c3"), repo.state.value.entries.map { it.uuid })
        assertEquals(5L, repo.state.value.before)
        advanceTimeBy(2_001)
        runCurrent()
        assertEquals(listOf("n1"), repo.state.value.entries.map { it.uuid })
        assertFalse(repo.state.value.cached)
        // The fresh copy is saved for next time.
        advanceTimeBy(3_000)
        runCurrent()
        assertEquals(listOf("n1"), cache.load("s-1")!!.entries.map { it.uuid })
    }

    @Test
    fun theCacheKeepsTheNewestEntriesAndResumesPagingFromThem() = runTest {
        val cache = TranscriptCache(MemoryFileCache()) { 1L }
        val many = (1..400).map { TranscriptEntry(offset = it * 100L, uuid = "e$it", role = "user", blocks = listOf(Block(type = Block.TEXT, text = "m$it"))) }
        cache.save("s", many, before = null)
        val saved = cache.load("s")!!
        assertEquals(TranscriptCache.MAX_ENTRIES, saved.entries.size)
        assertEquals("e400", saved.entries.last().uuid)
        assertEquals(saved.entries.first().offset, saved.before, "older pages load from the first kept entry")
        cache.clearAll()
        assertNull(cache.load("s"))
    }

    @Test
    fun clearingTheCacheRemovesEveryTranscriptAndCountsBytes() = runTest {
        var shared = 0
        val files = object : dev.pooltime.core.store.FileCache by MemoryFileCache() {
            override fun clearShared() {
                shared++
            }
        }
        val cache = TranscriptCache(files) { 1L }
        cache.save("s", listOf(TranscriptEntry(uuid = "a", role = "user", blocks = listOf(Block(type = Block.TEXT, text = "x")))), before = null)
        // A file the index lost (an interrupted write) goes too.
        files.write("transcript-orphan.json", "{}")
        files.write("snapshot.json", "{}")
        cache.clearAll()
        assertEquals(listOf("snapshot.json"), files.names())
        assertEquals(1, shared)
        // The size cap is in bytes: four-byte characters count four times.
        assertEquals(4, TranscriptCache.utf8Size("\uD83D\uDE00"))
        assertEquals(6, TranscriptCache.utf8Size("é✓a"))
    }

    @Test
    fun aServerWithoutTheTranscriptRouteFallsBackAtOnce() = runTest {
        // A fleet server from before transcripts answers the GET with 405 (the route is POST only).
        val engine = testEngine(testScheduler) { respond("", HttpStatusCode.MethodNotAllowed) }
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(store) { s, _, t -> FleetApi(engine, s, t) }
        val repo = TranscriptRepository(conn, "s-1", backgroundScope, io = StandardTestDispatcher(testScheduler))
        repo.start()
        runCurrent()
        assertTrue(repo.state.value.unsupported)
    }
}
