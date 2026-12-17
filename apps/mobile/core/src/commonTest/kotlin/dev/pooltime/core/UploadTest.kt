package dev.pooltime.core

import dev.pooltime.core.drafts.Draft
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.upload.ByteReader
import dev.pooltime.core.upload.SessionUploads
import dev.pooltime.core.upload.Sha256
import dev.pooltime.core.upload.UploadPhase
import dev.pooltime.core.upload.UploadSource
import dev.pooltime.core.upload.canUpload
import dev.pooltime.core.upload.sizeLabel
import dev.pooltime.core.upload.uploadedLine
import io.ktor.client.engine.mock.MockRequestHandleScope
import io.ktor.client.request.HttpRequestData
import io.ktor.client.request.HttpResponseData
import io.ktor.client.engine.mock.respond
import io.ktor.client.engine.mock.toByteArray
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpMethod
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import kotlinx.coroutines.test.resetMain
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Uploading a file from the phone to a session's folder: hash, chunks, resume, finish, the composer's line. */
class UploadTest {
    /** A file in memory, read as a stream. */
    private class Mem(val bytes: ByteArray, override val name: String = "clip.mp4", override val mime: String = "video/mp4", override val size: Long? = bytes.size.toLong()) : UploadSource {
        var opens = 0
        override fun open(): ByteReader {
            opens++
            var at = 0
            return object : ByteReader {
                override fun read(buf: ByteArray, off: Int, len: Int): Int {
                    if (at >= bytes.size) return -1
                    val n = minOf(len, bytes.size - at)
                    bytes.copyInto(buf, off, at, at + n)
                    at += n
                    return n
                }
                override fun close() {}
            }
        }
    }

    /** The server's side of uploads, in memory: chunks it holds, and what it answers. */
    private class FakeServer(val chunkSize: Int = 4) {
        val calls = mutableListOf<String>()
        val chunks = HashMap<Int, ByteArray>()
        var size = 0L
        var sha = ""
        var failPut: Int? = null
        var createStatus: Int? = null
        var fetchingAnswers = 1
        val json = headersOf(HttpHeaders.ContentType, "application/json")
        val count get() = ((size + chunkSize - 1) / chunkSize).toInt()

        fun status(state: String, path: String? = null) =
            """{"upload_id":"u1","name":"clip.mp4","size":$size,"sha256":"$sha","mime":"video/mp4","chunk_size":$chunkSize,"chunks":$count,""" +
                """"received":[${chunks.keys.sorted().joinToString(",")}],"state":"$state"${path?.let { ",\"path\":\"$it\"" } ?: ""}}"""

        val handler: suspend MockRequestHandleScope.(HttpRequestData) -> HttpResponseData = h@{ req ->
            val path = req.url.encodedPath.removePrefix("/fleet/v1")
            calls += "${req.method.value} $path"
            when {
                req.method == HttpMethod.Post && path.endsWith("/uploads") -> {
                    createStatus?.let { return@h respond("""{"error":"refused ($it)"}""", HttpStatusCode.fromValue(it), json) }
                    val o = Json.parseToJsonElement(req.body.toByteArray().decodeToString()).jsonObject
                    size = o["size"]!!.jsonPrimitive.content.toLong()
                    sha = o["sha256"]!!.jsonPrimitive.content
                    respond(status("receiving"), HttpStatusCode.OK, json)
                }
                req.method == HttpMethod.Put -> {
                    val i = path.substringAfterLast('/').toInt()
                    if (failPut == i) {
                        failPut = null
                        throw IllegalStateException("connection reset")
                    }
                    chunks[i] = req.body.toByteArray().copyOf() // the sender reuses its buffer once answered
                    respond("", HttpStatusCode.NoContent)
                }
                path.endsWith("/finish") -> {
                    if (chunks.size < count) respond("""{"error":"chunks missing"}""", HttpStatusCode.Conflict, json)
                    else if (fetchingAnswers-- > 0) respond(status("fetching"), HttpStatusCode.Accepted, json)
                    else respond(status("done", ".pooltime-uploads/clip.mp4"), HttpStatusCode.OK, json)
                }
                req.method == HttpMethod.Delete -> respond("", HttpStatusCode.NoContent)
                else -> respond(status("receiving"), HttpStatusCode.OK, json)
            }
        }

        fun file(): ByteArray = (0 until count).flatMap { chunks[it]!!.toList() }.toByteArray()
    }

    private val data = "0123456789".encodeToByteArray()

    /** Runs the uploads (background work, which advanceUntilIdle leaves alone) through any backoff. */
    private fun TestScope.settle() {
        repeat(10) {
            runCurrent()
            advanceTimeBy(5_000)
        }
        runCurrent()
    }

    private fun TestScope.uploads(server: FakeServer, drafts: DraftStore? = null, max: Long = 100L * 1024 * 1024, scope: CoroutineScope = backgroundScope): SessionUploads {
        val api = FleetApi(testEngine(testScheduler, server.handler), "https://fleet.example.lan:3470", "ptf_test")
        val d = StandardTestDispatcher(testScheduler)
        return SessionUploads("s1", scope, { api }, drafts, d, d, max, liveProgress = false)
    }

    @Test
    fun aPickedFileIsSentInChunksAndItsLineGoesInTheComposer() = runTest {
        val server = FakeServer()
        val u = uploads(server)
        val lines = mutableListOf<String>()
        u.composer = dev.pooltime.core.upload.UploadComposer { lines += it }
        u.start(Mem(data))
        settle()
        assertEquals(listOf("Uploaded .pooltime-uploads/clip.mp4 (video/mp4, 10 bytes)"), lines, "${u.ui.value} ${server.calls}")
        assertContentEquals(data, server.file())
        assertEquals(Sha256().apply { update(data) }.hex(), server.sha)
        assertEquals(
            listOf("POST /sessions/s1/uploads", "PUT /uploads/u1/chunks/0", "PUT /uploads/u1/chunks/1", "PUT /uploads/u1/chunks/2", "POST /uploads/u1/finish", "POST /uploads/u1/finish"),
            server.calls,
        )
        assertNull(u.ui.value)
    }

    @Test
    fun aDroppedChunkResumesWithWhatTheServerLacks() = runTest {
        val server = FakeServer().apply { failPut = 1 }
        val u = uploads(server)
        val lines = mutableListOf<String>()
        u.composer = dev.pooltime.core.upload.UploadComposer { lines += it }
        val src = Mem(data)
        u.start(src)
        settle()
        assertEquals(1, lines.size)
        assertContentEquals(data, server.file())
        assertEquals(
            listOf(
                "POST /sessions/s1/uploads", "PUT /uploads/u1/chunks/0", "PUT /uploads/u1/chunks/1",
                // Asks which chunks it has, then sends only the rest.
                "GET /uploads/u1", "PUT /uploads/u1/chunks/1", "PUT /uploads/u1/chunks/2",
                "POST /uploads/u1/finish", "POST /uploads/u1/finish",
            ),
            server.calls,
        )
        // Hashed once, read twice to send (the second time from where the server stopped).
        assertEquals(3, src.opens)
    }

    @Test
    fun aTooBigFileIsRefusedBeforeAnyRequest() = runTest {
        val server = FakeServer()
        val u = uploads(server, max = 8)
        u.start(Mem(data))
        settle()
        assertEquals(UploadPhase.Failed, u.ui.value?.phase)
        assertTrue(u.ui.value!!.error!!.contains("can't be uploaded"), u.ui.value!!.error)
        assertEquals(emptyList(), server.calls)
        // The size the system did not say is counted while hashing, and refused all the same.
        u.dismiss()
        u.start(Mem(data, size = null))
        settle()
        assertEquals(UploadPhase.Failed, u.ui.value?.phase)
        assertEquals(emptyList(), server.calls)
    }

    @Test
    fun refusalsSayWhy() = runTest {
        for ((status, words) in listOf(409 to "can't take uploads", 413 to "too big", 507 to "full")) {
            val server = FakeServer().apply { createStatus = status }
            val u = uploads(server)
            u.start(Mem(data))
            settle()
            val ui = u.ui.value!!
            assertEquals(UploadPhase.Failed, ui.phase)
            assertTrue(ui.error!!.contains(words), "$status: ${ui.error}")
        }
    }

    @Test
    fun cancelTellsTheServerToDropIt() = runTest {
        val server = FakeServer().apply { failPut = 0 }
        val u = uploads(server)
        u.start(Mem(data))
        // Stops while it waits to try the chunk again.
        testScheduler.advanceTimeBy(500)
        testScheduler.runCurrent()
        assertEquals(UploadPhase.Waiting, u.ui.value?.phase)
        u.cancel()
        settle()
        assertNull(u.ui.value)
        assertEquals("DELETE /uploads/u1", server.calls.last())
        assertFalse(server.calls.any { it.endsWith("/finish") })
    }

    @Test
    fun withTheScreenGoneTheLineGoesInTheDraft() = runTest {
        val drafts = DraftStore(testDriver(), backgroundScope)
        drafts.update(DraftKeys.session("s1"), Draft("look at this", selStart = 12, selEnd = 12))
        val u = uploads(FakeServer(), drafts)
        u.start(Mem(data))
        settle()
        assertEquals("look at this\nUploaded .pooltime-uploads/clip.mp4 (video/mp4, 10 bytes)", drafts.load(DraftKeys.session("s1")).text)
    }

    @Test
    fun theOpenSessionsComposerGetsTheLineAtItsCursor() = runTest {
        kotlinx.coroutines.Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        try {
            val server = FakeServer()
            val store = dev.pooltime.core.store.CredentialStore(dev.pooltime.core.store.MemoryStore())
                .apply { save(dev.pooltime.core.store.Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")) }
            val conn = dev.pooltime.core.repo.ConnectionRepository(store) { srv, _, t -> FleetApi(testEngine(testScheduler, server.handler), srv, t) }
            val d = StandardTestDispatcher(testScheduler)
            val uploads = dev.pooltime.core.upload.Uploads(backgroundScope, { conn.api() }, null, d, d, sleep = { kotlinx.coroutines.delay(it) }, liveProgress = false)
            val vm = dev.pooltime.core.vm.SessionDetailViewModel(
                "s1", dev.pooltime.core.repo.SessionsRepository(conn, backgroundScope), conn, DraftStore(testDriver(), backgroundScope),
                compute = d, uploads = uploads,
            )
            vm.onComposer("see this\nthanks", 8)
            vm.uploadFile(Mem(data))
            settle()
            assertEquals("see this\nUploaded .pooltime-uploads/clip.mp4 (video/mp4, 10 bytes)\nthanks", vm.ui.value.reply)
        } finally {
            kotlinx.coroutines.Dispatchers.resetMain()
        }
    }

    @Test
    fun filesAreOfferedOnlyWhenTheMachineAndTheServerTakeThem() {
        val m = MachineInfo(name = "mini-1", capabilities = listOf(Capability.REPLY, Capability.UPLOADS))
        val s = Snapshot(serverCapabilities = listOf(Capability.UPLOADS))
        assertTrue(canUpload(m, s))
        assertFalse(canUpload(m.copy(capabilities = listOf(Capability.REPLY)), s))
        assertFalse(canUpload(m, Snapshot()))
        assertFalse(canUpload(null, s))
    }

    @Test
    fun aSharedFileGoesOnlyToSessionsWhoseMachineTakesIt() {
        val snap = Snapshot(
            machines = listOf(
                MachineInfo(name = "new", capabilities = listOf(Capability.UPLOADS)),
                MachineInfo(name = "old", capabilities = listOf(Capability.REPLY)),
            ),
            sessions = listOf(
                dev.pooltime.core.proto.FleetSession(sessionId = "a", machine = "new"),
                dev.pooltime.core.proto.FleetSession(sessionId = "b", machine = "old"),
            ),
            serverCapabilities = listOf(Capability.UPLOADS),
        )
        assertEquals(listOf("a"), dev.pooltime.core.upload.uploadTargets(snap).map { it.sessionId })
        assertEquals(emptyList(), dev.pooltime.core.upload.uploadTargets(snap.copy(serverCapabilities = emptyList())))
        assertTrue(!dev.pooltime.core.Shared("", files = listOf(Mem(data))).isEmpty)
    }

    @Test
    fun sizesReadDecimal() {
        assertEquals("10 bytes", sizeLabel(10))
        assertEquals("4.2 KB", sizeLabel(4_200))
        assertEquals("42.1 MB", sizeLabel(42_100_000))
        assertEquals("104.9 MB", sizeLabel(100L * 1024 * 1024))
        assertEquals("Uploaded a/b.bin (application/octet-stream, 1.0 MB)", uploadedLine("a/b.bin", "", 1_000_000))
    }
}
