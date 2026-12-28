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
import dev.pooltime.core.upload.UploadComposer
import dev.pooltime.core.upload.sizeLabel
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

/** Uploading a file from the phone to a session's folder: hash, chunks, resume, finish, the composer's tag. */
class UploadTest {
    /** A composer that numbers uploads from 1 and notes what happens to them. */
    private class Rec : UploadComposer {
        val events = mutableListOf<String>()
        private var next = 1
        override fun add(name: String, mime: String, size: Long?): Int = next++.also { events += "add $it $name" }
        override fun done(id: Int, path: String, size: Long) {
            events += "done $id $path $size"
        }
        override fun failed(id: Int, error: String) {
            events += "failed $id"
        }
        override fun shared(s: dev.pooltime.core.Shared) {
            events += "shared ${s.text}"
        }
    }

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
        val replies = mutableListOf<String>()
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
                path.endsWith("/reply") -> {
                    replies += req.body.toByteArray().decodeToString()
                    respond("""{"machine":"mini-1","result":{"ok":true}}""", HttpStatusCode.OK, json)
                }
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
        val rec = Rec()
        u.composer = rec
        assertEquals(1, u.start(Mem(data)))
        assertEquals(UploadPhase.Hashing, u.live.value[1]?.phase)
        settle()
        assertEquals(listOf("add 1 clip.mp4", "done 1 .pooltime-uploads/clip.mp4 10"), rec.events, "${u.live.value} ${server.calls}")
        assertContentEquals(data, server.file())
        assertEquals(Sha256().apply { update(data) }.hex(), server.sha)
        assertEquals(
            listOf("POST /sessions/s1/uploads", "PUT /uploads/u1/chunks/0", "PUT /uploads/u1/chunks/1", "PUT /uploads/u1/chunks/2", "POST /uploads/u1/finish", "POST /uploads/u1/finish"),
            server.calls,
        )
        assertTrue(u.live.value.isEmpty())
    }

    @Test
    fun aDroppedChunkResumesWithWhatTheServerLacks() = runTest {
        val server = FakeServer().apply { failPut = 1 }
        val u = uploads(server)
        val rec = Rec()
        u.composer = rec
        val src = Mem(data)
        u.start(src)
        settle()
        assertEquals(listOf("add 1 clip.mp4", "done 1 .pooltime-uploads/clip.mp4 10"), rec.events)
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
        val rec = Rec()
        u.composer = rec
        u.start(Mem(data))
        settle()
        assertEquals(UploadPhase.Failed, u.live.value[1]?.phase)
        assertTrue(u.live.value[1]!!.error!!.contains("can't be uploaded"), u.live.value[1]!!.error)
        assertEquals(emptyList(), server.calls)
        // The size the system did not say is counted while hashing, and refused all the same; a
        // failed upload does not hold up the next.
        u.start(Mem(data, size = null))
        settle()
        assertEquals(UploadPhase.Failed, u.live.value[2]?.phase)
        assertEquals(listOf("add 1 clip.mp4", "failed 1", "add 2 clip.mp4", "failed 2"), rec.events)
        assertEquals(emptyList(), server.calls)
    }

    @Test
    fun refusalsSayWhy() = runTest {
        for ((status, words) in listOf(409 to "can't take uploads", 413 to "too big", 507 to "full")) {
            val server = FakeServer().apply { createStatus = status }
            val u = uploads(server)
            u.composer = Rec()
            u.start(Mem(data))
            settle()
            val ui = u.live.value[1]!!
            assertEquals(UploadPhase.Failed, ui.phase)
            assertTrue(ui.error!!.contains(words), "$status: ${ui.error}")
        }
    }

    @Test
    fun cancelTellsTheServerToDropIt() = runTest {
        val server = FakeServer().apply { failPut = 0 }
        val u = uploads(server)
        u.composer = Rec()
        u.start(Mem(data))
        // Stops while it waits to try the chunk again.
        testScheduler.advanceTimeBy(500)
        testScheduler.runCurrent()
        assertEquals(UploadPhase.Waiting, u.live.value[1]?.phase)
        u.cancel(1)
        settle()
        assertNull(u.live.value[1])
        assertEquals("DELETE /uploads/u1", server.calls.last())
        assertFalse(server.calls.any { it.endsWith("/finish") })
    }

    @Test
    fun withTheScreenGoneTheTagGoesInTheDraft() = runTest {
        val drafts = DraftStore(testDriver(), backgroundScope)
        drafts.update(DraftKeys.session("s1"), Draft("look at this", selStart = 12, selEnd = 12))
        val u = uploads(FakeServer(), drafts)
        u.start(Mem(data))
        // The tag is there at once, uploading.
        val going = drafts.load(DraftKeys.session("s1"))
        assertEquals("look at this [File #1: clip.mp4] ", going.text)
        assertEquals(going.text.length, going.selStart)
        assertNull(going.files.single().path)
        settle()
        val done = drafts.load(DraftKeys.session("s1"))
        assertEquals("look at this [File #1: clip.mp4] ", done.text)
        assertEquals(".pooltime-uploads/clip.mp4", done.files.single().path)
        assertEquals(10L, done.files.single().size)
    }

    @Test
    fun aFailedUploadIsRetriedWithItsFile() = runTest {
        val server = FakeServer().apply { createStatus = 507 }
        val u = uploads(server)
        val rec = Rec()
        u.composer = rec
        u.start(Mem(data))
        settle()
        assertTrue(u.canRetry(1))
        server.createStatus = null
        assertTrue(u.retry(1))
        settle()
        assertEquals(listOf("add 1 clip.mp4", "failed 1", "done 1 .pooltime-uploads/clip.mp4 10"), rec.events)
        assertFalse(u.canRetry(1))
        assertFalse(u.retry(1))
    }

    @Test
    fun theOpenSessionsComposerGetsTheTagAtItsCursorAndSendsItsPath() = runTest {
        kotlinx.coroutines.Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        try {
            val server = FakeServer().apply { failPut = 0 } // it waits a moment for the network
            val store = dev.pooltime.core.store.CredentialStore(dev.pooltime.core.store.MemoryStore())
                .apply { save(dev.pooltime.core.store.Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")) }
            val conn = dev.pooltime.core.repo.ConnectionRepository(store) { srv, _, t -> FleetApi(testEngine(testScheduler, server.handler), srv, t) }
            val d = StandardTestDispatcher(testScheduler)
            val uploads = dev.pooltime.core.upload.Uploads(backgroundScope, { conn.api() }, null, d, d, sleep = { kotlinx.coroutines.delay(it) }, liveProgress = false)
            val repo = dev.pooltime.core.repo.SessionsRepository(conn, backgroundScope)
            val vm = dev.pooltime.core.vm.SessionDetailViewModel(
                "s1", repo, conn, DraftStore(testDriver(), backgroundScope),
                compute = d, outbox = liveOutbox(repo, backgroundScope), uploads = uploads,
            )
            vm.onComposer("see this\nthanks", 8)
            vm.uploadFile(Mem(data))
            // The tag goes in at the cursor at once; Send waits for the upload.
            runCurrent()
            assertEquals("see this [File #1: clip.mp4]\nthanks", vm.ui.value.reply)
            assertEquals(dev.pooltime.core.drafts.AttachmentState.Uploading, vm.ui.value.attachments.single().state)
            assertTrue(vm.ui.value.sendBlocked != null)
            vm.sendReply()
            settle()
            assertEquals(emptyList(), server.replies)
            assertEquals(dev.pooltime.core.drafts.AttachmentState.Ready, vm.ui.value.attachments.single().state)
            assertNull(vm.ui.value.sendBlocked)
            // Sent, the tag names the file where it is on the machine.
            vm.sendReply()
            settle()
            val sent = Json.parseToJsonElement(server.replies.single()).jsonObject["text"]!!.jsonPrimitive.content
            assertEquals("see this [File #1: .pooltime-uploads/clip.mp4 (video/mp4, 10 bytes)]\nthanks", sent)
        } finally {
            kotlinx.coroutines.Dispatchers.resetMain()
        }
    }

    @Test
    fun aCutUploadTagKeepsUploadingUntilTheGraceIsOver() = runTest {
        kotlinx.coroutines.Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        try {
            val server = FakeServer().apply { failPut = 0 }
            val store = dev.pooltime.core.store.CredentialStore(dev.pooltime.core.store.MemoryStore())
                .apply { save(dev.pooltime.core.store.Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")) }
            val conn = dev.pooltime.core.repo.ConnectionRepository(store) { srv, _, t -> FleetApi(testEngine(testScheduler, server.handler), srv, t) }
            val d = StandardTestDispatcher(testScheduler)
            // Never comes back from the network, so it is still going when the grace ends.
            val uploads = dev.pooltime.core.upload.Uploads(backgroundScope, { conn.api() }, null, d, d, sleep = { kotlinx.coroutines.delay(10 * 60_000L) }, liveProgress = false)
            val repo = dev.pooltime.core.repo.SessionsRepository(conn, backgroundScope)
            val vm = dev.pooltime.core.vm.SessionDetailViewModel(
                "s1", repo, conn, DraftStore(testDriver(), backgroundScope),
                compute = d, outbox = liveOutbox(repo, backgroundScope), uploads = uploads,
            )
            vm.onComposer("see ", 4)
            vm.uploadFile(Mem(data))
            runCurrent()
            val tagged = vm.ui.value.reply
            // Cut, then pasted back: the same upload, still going.
            vm.onComposer("see ", 4)
            runCurrent()
            assertTrue(vm.ui.value.files.isEmpty())
            assertTrue(uploads.of("s1").knows(1))
            vm.onComposer(tagged, tagged.length)
            runCurrent()
            assertEquals(listOf(1), vm.ui.value.files.map { it.id })
            assertEquals(dev.pooltime.core.drafts.AttachmentState.Uploading, vm.ui.value.attachments.single().state)
            // Cut and left: once the grace is over the upload stops and the server drops it.
            vm.onComposer("see ", 4)
            advanceTimeBy(dev.pooltime.core.vm.REMOVED_GRACE_MS + 1)
            runCurrent()
            assertFalse(uploads.of("s1").knows(1))
            assertEquals("DELETE /uploads/u1", server.calls.last())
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
    }
}
