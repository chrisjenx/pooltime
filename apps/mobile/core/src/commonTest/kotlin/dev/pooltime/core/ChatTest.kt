package dev.pooltime.core

import dev.pooltime.core.chat.ChatImage
import dev.pooltime.core.chat.ChatRepository
import dev.pooltime.core.chat.MessageStatus
import dev.pooltime.core.chat.StreamAssembly
import dev.pooltime.core.chat.Turn
import dev.pooltime.core.chat.defaultModel
import dev.pooltime.core.chat.messagesRequest
import dev.pooltime.core.chat.parseModels
import dev.pooltime.core.chat.titleOf
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.net.SseEvent
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.store.Preferences
import io.ktor.client.engine.mock.respond
import io.ktor.client.request.HttpRequestData
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpStatusCode
import io.ktor.http.content.TextContent
import io.ktor.http.headersOf
import io.ktor.utils.io.ByteReadChannel
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

private fun ev(type: String, data: String) = SseEvent(type, data)

private val STREAM = listOf(
    ev("message_start", """{"type":"message_start","message":{"id":"m","model":"claude-test"}}"""),
    ev("content_block_start", """{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"""),
    ev("ping", """{"type":"ping"}"""),
    ev("content_block_delta", """{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hel"}}"""),
    ev("content_block_delta", """{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"lo **there**"}}"""),
    ev("content_block_stop", """{"type":"content_block_stop","index":0}"""),
    ev("message_delta", """{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5}}"""),
    ev("message_stop", """{"type":"message_stop"}"""),
)

private fun sse(events: List<SseEvent>) = events.joinToString("") { "event: ${it.event}\ndata: ${it.data}\n\n" }

class ChatTest {
    @Test
    fun theAssemblyAppendsDeltasAndEndsOnStop() {
        val a = StreamAssembly()
        val changed = STREAM.map { a.apply(it) }
        assertEquals("Hello **there**", a.text)
        assertEquals("claude-test", a.model)
        assertEquals("end_turn", a.stopReason)
        assertEquals(5, a.outputTokens)
        assertTrue(a.done)
        assertEquals(listOf(false, false, false, true, true, false, false, true), changed)
        val e = StreamAssembly()
        e.apply(ev("error", """{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"""))
        assertEquals("Overloaded", e.error)
        val cut = StreamAssembly()
        cut.apply(STREAM[3])
        cut.interrupted("closed")
        assertEquals("closed", cut.error)
    }

    @Test
    fun requestsAreStreamingWithImagesBeforeText() {
        val body = FleetJson.parseToJsonElement(
            messagesRequest("m1", listOf(Turn("user", "what is this?", listOf(ChatImage("image/jpeg", "AAAA"))), Turn("assistant", "a cat"))),
        ).jsonObject
        assertEquals("true", body["stream"]!!.jsonPrimitive.content)
        val first = body["messages"]!!.jsonArray[0].jsonObject["content"]!!.jsonArray
        assertEquals(listOf("image", "text"), first.map { it.jsonObject["type"]!!.jsonPrimitive.content })
        assertEquals("AAAA", first[0].jsonObject["source"]!!.jsonObject["data"]!!.jsonPrimitive.content)
    }

    @Test
    fun modelsAndTitles() {
        val m = parseModels("""{"data":[{"id":"claude-opus-x","display_name":"Opus"},{"id":"claude-sonnet-y","display_name":"Sonnet"}]}""")
        assertEquals("claude-sonnet-y", defaultModel(m))
        assertEquals("How do I fix the login", titleOf("How do I fix the login redirect bug?"))
        assertEquals("New chat", titleOf("   "))
    }

    private val creds = Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")

    @Test
    fun aConversationStreamsIntoTheDatabase() = runTest {
        val requests = mutableListOf<HttpRequestData>()
        var reply = sse(STREAM)
        val engine = testEngine(testScheduler) { req ->
            requests += req
            if (reply.isEmpty()) respond("""{"error":"this fleet server does not run inside a pool"}""", HttpStatusCode.NotFound)
            else respond(ByteReadChannel(reply), HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "text/event-stream"))
        }
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(store) { s, _, t -> FleetApi(engine, s, t) }
        var n = 0
        val chat = ChatRepository(testDriver(), conn, Preferences(MemoryStore()), backgroundScope, clock = { 1_000L + n }, newId = { "id${n++}" })
        val conv = chat.newConversation("claude-test")
        chat.send(conv, "Say hello to the team please today")
        runCurrent()
        var msgs = chat.messages(conv).first()
        assertEquals(listOf("user", "assistant"), msgs.map { it.role })
        assertEquals("Hello **there**", msgs[1].text)
        assertEquals(MessageStatus.Done, msgs[1].status)
        assertNull(chat.streaming.value[conv])
        assertEquals("Say hello to the team please", chat.conversation(conv)!!.title)
        val req = requests.single()
        assertTrue(req.url.encodedPath.endsWith("/fleet/v1/pool/v1/messages"))
        assertEquals("2023-06-01", req.headers["anthropic-version"])
        assertTrue((req.body as TextContent).text.contains("\"model\":\"claude-test\""))

        // Regenerate replaces the answer; the request carries only the user turn.
        reply = sse(STREAM.take(3) + ev("content_block_delta", """{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi again"}}""") + STREAM.drop(5))
        chat.regenerate(conv)
        runCurrent()
        msgs = chat.messages(conv).first()
        assertEquals(listOf("Say hello to the team please today", "Hi again"), msgs.map { it.text })
        assertEquals(1, FleetJson.parseToJsonElement((requests.last().body as TextContent).text).jsonObject["messages"]!!.jsonArray.size)

        // A standalone server (no pool) fails the answer with that reason.
        reply = ""
        chat.editLast(conv, "Say hi", emptyList())
        runCurrent()
        msgs = chat.messages(conv).first()
        assertEquals("Say hi", msgs[0].text)
        assertEquals(MessageStatus.Error, msgs[1].status)
        assertTrue(msgs[1].error!!.contains("without a pool"), msgs[1].error)
        // The pictures are those left at the edit; with nothing to send the message stays.
        chat.editLast(conv, "What is this?", listOf(ChatImage("image/jpeg", "AAAA")))
        runCurrent()
        chat.editLast(conv, "And this?", listOf(ChatImage("image/jpeg", "BBBB")))
        runCurrent()
        assertEquals(listOf("BBBB"), chat.messages(conv).first()[0].images.map { it.data })
        chat.editLast(conv, " ", emptyList())
        runCurrent()
        assertEquals("And this?", chat.messages(conv).first()[0].text)
        // Leaving the fleet deletes every conversation.
        chat.clearAll()
        assertEquals(emptyList(), chat.conversations.first())
        assertEquals(emptyList(), chat.messages(conv).first())
        assertNull(chat.lastModel)
    }

    @Test
    fun pinnedChatsComeFirstAndSearchFindsTitlesAndMessages() = runTest {
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(store) { s, _, t -> FleetApi(testEngine(testScheduler) { respond("", HttpStatusCode.NotFound) }, s, t) }
        var n = 0
        val chat = ChatRepository(testDriver(), conn, Preferences(MemoryStore()), backgroundScope, clock = { 1_000L + n }, newId = { "id${n++}" })
        val a = chat.newConversation("m")
        chat.rename(a, "Trip ideas")
        val b = chat.newConversation("m")
        chat.rename(b, "Regex help")
        assertEquals(listOf(b, a), chat.conversations.first().map { it.id })
        chat.setPinned(a, true)
        assertEquals(listOf(a, b), chat.conversations.first().map { it.id })
        assertTrue(chat.conversations.first().first().pinned)
        assertEquals(listOf(b), chat.search("regex").map { it.id })
        // Message text is searched too (the failed answer below still stores the question).
        chat.send(b, "How do I match a UUID with a lookahead")
        runCurrent()
        assertEquals(listOf(b), chat.search("lookahead").map { it.id })
        assertEquals(emptyList(), chat.search("nothing like this"))
    }

    @Test
    fun anUntouchedNewChatIsReusedInsteadOfPilingUp() = runTest {
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(store) { s, _, t -> FleetApi(testEngine(testScheduler) { respond("", HttpStatusCode.NotFound) }, s, t) }
        var n = 0
        val chat = ChatRepository(testDriver(), conn, Preferences(MemoryStore()), backgroundScope, clock = { 1_000L + n }, newId = { "id${n++}" })
        val a = chat.newConversation("m1")
        assertEquals(a, chat.newConversation("m2"))
        assertEquals("m2", chat.conversation(a)!!.model)
        chat.send(a, "hello")
        runCurrent()
        val b = chat.newConversation("m2")
        assertTrue(b != a)
        chat.rename(b, "Kept")
        assertTrue(chat.newConversation("m2") !in listOf(a, b))
    }
}
