package dev.pooltime.core

import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.proto.UploadState
import io.ktor.client.engine.mock.MockEngine
import io.ktor.client.engine.mock.MockRequestHandleScope
import io.ktor.client.engine.mock.respond
import io.ktor.client.engine.mock.toByteArray
import io.ktor.client.request.HttpRequestData
import io.ktor.client.request.HttpResponseData
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpMethod
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertTrue

/** The upload calls a view makes (`/fleet/v1/sessions/{id}/uploads`, `/fleet/v1/uploads/…`). */
class UploadApiTest {
    private val json = headersOf(HttpHeaders.ContentType, "application/json")
    private val seen = mutableListOf<Pair<HttpRequestData, ByteArray>>()

    private fun api(handler: suspend MockRequestHandleScope.(HttpRequestData) -> HttpResponseData) = FleetApi(
        MockEngine { req ->
            seen += req to req.body.toByteArray()
            handler(req)
        },
        "https://fleet.example.lan:3470",
        "ptf_test",
    )

    private val status = """{"upload_id":"u1","name":"clip.mp4","size":10,"sha256":"ab","mime":"video/mp4","chunk_size":4,"chunks":3,"received":[0,2],"state":"receiving","future":1}"""

    @Test
    fun snapshotListsWhatTheServerCanDo() {
        val s = FleetJson.decodeFromString(Snapshot.serializer(), """{"machines":[],"sessions":[],"server_capabilities":["profiles","uploads"]}""")
        assertTrue(Capability.UPLOADS in s.serverCapabilities)
        assertEquals(emptyList(), FleetJson.decodeFromString(Snapshot.serializer(), """{"machines":[],"sessions":[]}""").serverCapabilities)
    }

    @Test
    fun createSendsTheFilesFactsAndReadsTheStatus() = runTest {
        val a = api { respond(status, HttpStatusCode.OK, json) }
        val s = a.createUpload("s 1", "clip.mp4", 10, "ab", "video/mp4")
        assertEquals("u1", s.uploadId)
        assertEquals(listOf(0, 2), s.received)
        assertEquals(3, s.chunks)
        assertEquals(4L, s.chunkSize)
        assertEquals(UploadState.Receiving, s.state)
        val (req, body) = seen.single()
        assertEquals(HttpMethod.Post, req.method)
        assertEquals("/fleet/v1/sessions/s%201/uploads", req.url.encodedPath)
        assertEquals("1", req.headers["x-pooltime-fleet"])
        assertEquals("Bearer ptf_test", req.headers[HttpHeaders.Authorization])
        val o = Json.parseToJsonElement(body.decodeToString()).jsonObject
        assertEquals("clip.mp4", o["name"]!!.jsonPrimitive.content)
        assertEquals("10", o["size"]!!.jsonPrimitive.content)
        assertEquals("ab", o["sha256"]!!.jsonPrimitive.content)
        assertEquals("video/mp4", o["mime"]!!.jsonPrimitive.content)
    }

    @Test
    fun aChunkIsItsRawBytes() = runTest {
        val a = api { respond("", HttpStatusCode.NoContent) }
        val bytes = byteArrayOf(0, 1, 2, -1)
        a.putUploadChunk("u1", 2, bytes)
        val (req, body) = seen.single()
        assertEquals(HttpMethod.Put, req.method)
        assertEquals("/fleet/v1/uploads/u1/chunks/2", req.url.encodedPath)
        assertEquals("application/octet-stream", req.body.contentType.toString())
        assertContentEquals(bytes, body)
        assertEquals("Bearer ptf_test", req.headers[HttpHeaders.Authorization])
        // With progress followed, the body is the same bytes.
        var sent = 0L
        a.putUploadChunk("u1", 3, bytes) { sent = it }
        assertContentEquals(bytes, seen.last().second)
        assertEquals("application/octet-stream", seen.last().first.body.contentType.toString())
        assertEquals(4L, sent)
    }

    @Test
    fun statusFinishAndCancelUseTheirPaths() = runTest {
        var finishes = 0
        val a = api { req ->
            when {
                req.url.encodedPath.endsWith("/finish") -> {
                    finishes++
                    if (finishes == 1) respond(status.replace("receiving", "fetching"), HttpStatusCode.Accepted, json)
                    else respond(status.replace("\"receiving\"", "\"done\",\"path\":\".pooltime-uploads/clip.mp4\""), HttpStatusCode.OK, json)
                }
                req.method == HttpMethod.Delete -> respond("", HttpStatusCode.NoContent)
                else -> respond(status, HttpStatusCode.OK, json)
            }
        }
        assertEquals(listOf(0, 2), a.uploadStatus("u1").received)
        assertEquals(UploadState.Fetching, a.finishUpload("u1").state)
        val done = a.finishUpload("u1")
        assertEquals(UploadState.Done, done.state)
        assertEquals(".pooltime-uploads/clip.mp4", done.path)
        a.deleteUpload("u1")
        assertEquals(
            listOf("GET /fleet/v1/uploads/u1", "POST /fleet/v1/uploads/u1/finish", "POST /fleet/v1/uploads/u1/finish", "DELETE /fleet/v1/uploads/u1"),
            seen.map { "${it.first.method.value} ${it.first.url.encodedPath}" },
        )
    }

    @Test
    fun refusalsCarryTheirStatus() = runTest {
        val a = api { respond("""{"error":"the server's upload space is full"}""", HttpStatusCode.fromValue(507), json) }
        val e = assertFailsWith<ApiError.Server> { a.createUpload("s1", "a", 1, "ab", "text/plain") }
        assertEquals(507, e.status)
        assertEquals("the server's upload space is full", e.message)
    }
}
