package dev.pooltime.core

import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.JoinCode
import dev.pooltime.core.proto.PastedImage
import io.ktor.client.engine.mock.MockEngine
import io.ktor.client.engine.mock.MockRequestHandleScope
import io.ktor.client.engine.mock.respond
import io.ktor.client.engine.mock.toByteArray
import io.ktor.client.request.HttpRequestData
import io.ktor.client.request.HttpResponseData
import io.ktor.http.HttpHeaders
import io.ktor.http.toHttpDate
import io.ktor.http.HttpMethod
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import io.ktor.utils.io.ByteReadChannel
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue

class FleetApiTest {
    private val json = headersOf(HttpHeaders.ContentType, "application/json")
    private val seen = mutableListOf<Pair<HttpRequestData, String>>()

    private fun api(
        token: String? = "ptf_test",
        handler: suspend MockRequestHandleScope.(HttpRequestData) -> HttpResponseData,
    ) = FleetApi(
        MockEngine { req ->
            seen += req to req.body.toByteArray().decodeToString()
            handler(req)
        },
        "https://fleet.example.lan:3470/",
        token,
    )

    @Test
    fun retryAfterIsSecondsOrADateWithinAMinute() {
        val now = 1_800_000_000_000L
        assertEquals(5_000L, FleetApi.retryAfterMs("5", now))
        assertEquals(60_000L, FleetApi.retryAfterMs("600", now))
        assertEquals(1_000L, FleetApi.retryAfterMs("0", now))
        assertEquals(30_000L, FleetApi.retryAfterMs(io.ktor.util.date.GMTDate(now + 30_000).toHttpDate(), now))
        assertEquals(null, FleetApi.retryAfterMs("soon", now))
        assertEquals(null, FleetApi.retryAfterMs(null, now))
    }

    @Test
    fun aFileIsRetriedWhenTheProxyLimitsRequests() = runTest {
        var n = 0
        val a = api {
            n++
            if (n < 3) respond("""{"error":"too many requests"}""", HttpStatusCode.TooManyRequests, headersOf(HttpHeaders.RetryAfter, "1"))
            else respond("PNG", HttpStatusCode.OK)
        }
        assertEquals("PNG", a.file("mini-1", "/Users/me/My Designs/a.png").decodeToString())
        assertEquals(3, n)
        assertEquals("/fleet/v1/files/mini-1", seen.first().first.url.encodedPath)
        assertEquals("/Users/me/My Designs/a.png", seen.first().first.url.parameters["path"])
        // No session: the request is what older servers and agents know.
        assertEquals(null, seen.first().first.url.parameters["session"])
        // It gives up after a few tries.
        val b = api { respond("{}", HttpStatusCode.TooManyRequests, headersOf(HttpHeaders.RetryAfter, "1")) }
        val e = assertFailsWith<ApiError.Server> { b.file("mini-1", "/tmp/a.png") }
        assertEquals(429, e.status)
    }

    @Test
    fun aFileOpenedFromASessionNamesTheSession() = runTest {
        val a = api { respond("x", HttpStatusCode.OK) }
        a.file("mini-1", "/Users/me/mocks/proj-1/spec.md", "s-1 2")
        val url = seen.single().first.url
        assertEquals("/Users/me/mocks/proj-1/spec.md", url.parameters["path"])
        assertEquals("s-1 2", url.parameters["session"])
    }

    @Test
    fun everyRequestCarriesVersionAndToken() = runTest {
        val a = api { respond("""{"machines":[],"sessions":[]}""", HttpStatusCode.OK, json) }
        a.snapshot()
        val (req, _) = seen.single()
        assertEquals("https://fleet.example.lan:3470/fleet/v1/sessions", req.url.toString())
        assertEquals("1", req.headers["x-pooltime-fleet"])
        assertEquals("Bearer ptf_test", req.headers[HttpHeaders.Authorization])
    }

    @Test
    fun joinSendsTheSecretOnlyAndNoToken() = runTest {
        val a = api(token = null) { respond("""{"token":"ptf_x","role":"view","name":"phone"}""", HttpStatusCode.OK, json) }
        val resp = a.join(JoinCode("https://fleet.example.lan:3470", "ab".repeat(32), "s3cret"))
        assertEquals("view", resp.role)
        val (req, body) = seen.single()
        assertEquals(HttpMethod.Post, req.method)
        assertNull(req.headers[HttpHeaders.Authorization])
        assertEquals("s3cret", Json.parseToJsonElement(body).jsonObject["code"]!!.jsonPrimitive.content)
    }

    @Test
    fun refusedJoinSaysWhy() = runTest {
        val a = api(token = null) { respond("""{"error":"invalid, used or expired join code"}""", HttpStatusCode.Forbidden, json) }
        val e = assertFailsWith<ApiError.Forbidden> { a.join(JoinCode("https://x:1", "ab".repeat(32), "c")) }
        assertTrue(e.message!!.contains("invalid, used or expired join code"))
    }

    @Test
    fun statusesMapToErrors() = runTest {
        for ((status, type) in listOf(401 to ApiError.Unauthorized::class, 403 to ApiError.Forbidden::class, 426 to ApiError.VersionMismatch::class, 500 to ApiError.Server::class)) {
            val a = api { respond("""{"error":"nope"}""", HttpStatusCode.fromValue(status), json) }
            val e = assertFailsWith<ApiError> { a.snapshot() }
            assertEquals(type, e::class, "status $status")
        }
        val a = api { respond("not json", HttpStatusCode.OK, json) }
        assertFailsWith<ApiError.Decode> { a.snapshot() }
    }

    @Test
    fun dispatchSendsTheViewsBody() = runTest {
        val a = api { respond("""{"machine":"mini-1","result":{"ok":true,"job_id":"a1b2c3d4"}}""", HttpStatusCode.OK, json) }
        val out = a.dispatch("example/app", "fix it", "fix it [Image #1]", machine = null, subdir = "api", images = listOf(PastedImage(1, "jpg", "aGk=")))
        assertEquals("mini-1", out.machine)
        val (req, body) = seen.single()
        assertEquals("/fleet/v1/dispatch", req.url.encodedPath)
        val o = Json.parseToJsonElement(body).jsonObject
        assertEquals("example/app", o["repo"]!!.jsonPrimitive.content)
        assertEquals("api", o["subdir"]!!.jsonPrimitive.content)
        assertEquals("false", o["attach"]!!.jsonPrimitive.content)
        assertEquals(1, o["images"]!!.jsonArray.size)
    }

    @Test
    fun dispatchWithNoProjectSendsFolderAndAnEmptyRepo() = runTest {
        val a = api { respond("""{"machine":"mini-1","result":{"ok":true,"job_id":"a1b2c3d4"}}""", HttpStatusCode.OK, json) }
        a.dispatch("", "sketch", "sketch a script", folder = true)
        val o = Json.parseToJsonElement(seen.single().second).jsonObject
        assertEquals("true", o["folder"]!!.jsonPrimitive.content)
        assertEquals("", o["repo"]!!.jsonPrimitive.content)
        assertTrue("subdir" !in o)
        // Left out when false: older servers never see it.
        a.dispatch("example/app", "fix it", "fix it")
        assertTrue("folder" !in Json.parseToJsonElement(seen.last().second).jsonObject)
    }

    @Test
    fun sessionActionsUseTheirPathsAndAFailedResultIsAnError() = runTest {
        val a = api { req ->
            if (req.url.encodedPath.endsWith("/stop")) {
                respond("""{"machine":"mini-1","result":{"ok":false,"error":"no such session"}}""", HttpStatusCode.OK, json)
            } else {
                respond("""{"machine":"mini-1","result":{"ok":true}}""", HttpStatusCode.OK, json)
            }
        }
        a.pin("s 1", true)
        a.rename("s1", "  new name ")
        a.reply("s1", "yes, do it")
        a.remove("s1")
        val e = assertFailsWith<ApiError.Server> { a.stop("s1") }
        assertTrue(e.message!!.contains("mini-1: no such session"))
        assertEquals(
            listOf("/fleet/v1/sessions/s%201/pin", "/fleet/v1/sessions/s1/rename", "/fleet/v1/sessions/s1/reply", "/fleet/v1/sessions/s1/remove", "/fleet/v1/sessions/s1/stop"),
            seen.map { it.first.url.encodedPath },
        )
        assertEquals("""{"pinned":true}""", seen[0].second)
        assertEquals("""{"name":"new name"}""", seen[1].second)
        assertFailsWith<IllegalArgumentException> { a.reply("s1", "  ") }
    }

    @Test
    fun setAutomatedPostsToTheSession() = runTest {
        val a = api { respond("""{"machine":"mini-1","result":{"ok":true}}""", HttpStatusCode.OK, json) }
        a.setAutomated("s1", true)
        assertEquals("/fleet/v1/sessions/s1/automated", seen[0].first.url.encodedPath)
        assertEquals("""{"automated":true}""", seen[0].second)
    }

    @Test
    fun eventsStreamSnapshotsAndSkipsOtherEvents() = runTest {
        val body = "event: snapshot\ndata: {\"machines\":[],\"sessions\":[{\"session_id\":\"a\",\"machine\":\"m\",\"state\":\"blocked\"}]}\n\n" +
            ": keepalive\n\nevent: other\ndata: {}\n\nevent: snapshot\ndata: {\"machines\":[],\"sessions\":[]}\n\n"
        val a = api { respond(ByteReadChannel(body), HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "text/event-stream")) }
        val snaps = a.events().toList()
        assertEquals(2, snaps.size)
        assertEquals("a", snaps[0].sessions.single().sessionId)
        assertTrue(snaps[1].sessions.isEmpty())
    }

    @Test
    fun poolCallsExplainAStandaloneServer() = runTest {
        val a = api {
            respond("""{"error":"this fleet server does not run inside a pool (`pooltime serve` with [fleet])"}""", HttpStatusCode.NotFound, json)
        }
        val e = assertIs<ApiError.NoPool>(assertFailsWith<ApiError> { a.poolGet("api/v1/status") })
        assertEquals("/fleet/v1/pool/api/v1/status", seen.single().first.url.encodedPath)
        // The explanation is said once: the server's own wording is not appended in parentheses.
        assertTrue("(" !in e.message!!, e.message)
    }

    @Test
    fun weightsAreReadAndSetByClassNumberOrCleared() = runTest {
        val a = api { respond("""{"weights":[{"project":"app","weight":3.0,"class":"heavy","configured":true,"sessions":2}],"can_apply":true}""", HttpStatusCode.OK, json) }
        val w = a.weights()
        assertEquals("heavy", w.weights.single().weightClass)
        assertTrue(w.canApply)
        a.setWeight("app", "light")
        a.setWeight("app", 2.5)
        a.setWeight("app", null)
        assertEquals(listOf(HttpMethod.Get, HttpMethod.Post, HttpMethod.Post, HttpMethod.Post), seen.map { it.first.method })
        assertTrue(seen.all { it.first.url.encodedPath == "/fleet/v1/weights" })
        assertEquals("""{"project":"app","weight":"light"}""", seen[1].second)
        assertEquals("""{"project":"app","weight":2.5}""", seen[2].second)
        assertEquals("""{"project":"app","weight":null}""", seen[3].second)
        assertFailsWith<IllegalArgumentException> { a.setWeight(" ", "heavy") }
    }

    /** A proxy's error page stood in the connection's banner as its source. */
    @Test
    fun aProxysErrorPageIsNotShown() = runTest {
        val api = FleetApi(testEngine(testScheduler) { respond("<html><head><title>502 Bad Gateway</title></head></html>", HttpStatusCode.BadGateway) }, "https://fleet.example.lan:3470", "ptf_test")
        val said = runCatching { api.snapshot() }.exceptionOrNull()?.message.orEmpty()
        assertTrue("502" in said && "<" !in said, said)
    }
}
