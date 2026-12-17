package dev.pooltime.core

import dev.pooltime.core.fixtures.Fixtures
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryFileCache
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.vm.WeightsViewModel
import io.ktor.client.engine.mock.respond
import io.ktor.client.request.HttpRequestData
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpMethod
import io.ktor.http.HttpStatusCode
import io.ktor.http.content.OutgoingContent
import io.ktor.http.headersOf
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** The settings' project weights: shown where the server has them, applied only on a tap. */
@OptIn(ExperimentalCoroutinesApi::class)
class WeightsTest {
    @AfterTest
    fun tearDown() = Dispatchers.resetMain()

    private val creds = Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")
    private val json = headersOf(HttpHeaders.ContentType, "application/json")
    private val seen = mutableListOf<Pair<HttpRequestData, String>>()

    /** The fixture after the suggestion for `app` was applied. */
    private val applied = Fixtures.weightsJson
        .replace("\"weight\": 2.0,\n      \"class\": \"medium\",\n      \"configured\": true,\n      \"observed\": 3.1", "\"weight\": 3.0,\n      \"class\": \"heavy\",\n      \"configured\": true,\n      \"observed\": 3.1")

    private fun TestScope.vm(capabilities: List<String>, post: () -> Pair<HttpStatusCode, String>): WeightsViewModel {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val engine = testEngine(testScheduler) { req ->
            val body = (req.body as? OutgoingContent.ByteArrayContent)?.bytes()?.decodeToString().orEmpty()
            seen += req to body
            if (req.method == HttpMethod.Post) {
                val (status, text) = post()
                respond(text, status, json)
            } else {
                respond(Fixtures.weightsJson, HttpStatusCode.OK, json)
            }
        }
        val conn = ConnectionRepository(CredentialStore(MemoryStore()).apply { save(creds) }) { s, _, t -> FleetApi(engine, s, t) }
        val snap = Snapshot(serverCapabilities = capabilities)
        val cache = MemoryFileCache().apply { write("snapshot.json", FleetJson.encodeToString(Snapshot.serializer(), snap)) }
        val repo = SessionsRepository(conn, backgroundScope, cache = cache)
        return WeightsViewModel(conn, repo).also { runCurrent() }
    }

    @Test
    fun an_older_server_shows_no_weights() = runTest {
        val vm = vm(emptyList()) { error("no post") }
        assertFalse(vm.ui.value.available)
    }

    @Test
    fun loading_lists_without_changing_anything_and_apply_sets_the_suggestion() = runTest {
        assertTrue(applied != Fixtures.weightsJson)
        val vm = vm(listOf(ServerCapability.WEIGHTS)) { HttpStatusCode.OK to applied }
        assertTrue(vm.ui.value.available)
        vm.refresh()
        runCurrent()
        val ui = vm.ui.value
        assertTrue(ui.loaded && ui.canApply)
        assertEquals(3, ui.weights.size)
        // Loading only reads: nothing is applied by itself.
        assertEquals(listOf(HttpMethod.Get), seen.map { it.first.method })
        assertEquals("/fleet/v1/weights", seen.single().first.url.encodedPath)

        vm.apply(ui.weights.first { it.project == "app" })
        runCurrent()
        val (req, body) = seen.last()
        assertEquals(HttpMethod.Post, req.method)
        assertEquals("/fleet/v1/weights", req.url.encodedPath)
        val o = Json.parseToJsonElement(body).jsonObject
        assertEquals("app", o["project"]!!.jsonPrimitive.content)
        // The suggestion's class, as the config would say it.
        assertEquals("heavy", o["weight"]!!.jsonPrimitive.content)
        assertTrue(o["weight"]!!.jsonPrimitive.isString)
        // The answer replaces the list.
        assertEquals("heavy", vm.ui.value.weights.first { it.project == "app" }.weightClass)
        assertNull(vm.ui.value.applying)
        assertNull(vm.ui.value.error)
    }

    @Test
    fun a_refused_apply_shows_the_servers_reason_and_keeps_the_list() = runTest {
        val vm = vm(listOf(ServerCapability.WEIGHTS)) { HttpStatusCode.Conflict to """{"error":"this fleet server has no config.toml to write"}""" }
        vm.refresh()
        runCurrent()
        vm.apply(vm.ui.value.weights.first())
        runCurrent()
        assertEquals("medium", vm.ui.value.weights.first().weightClass)
        assertTrue(vm.ui.value.error!!.contains("no config.toml"), vm.ui.value.error)
        assertNull(vm.ui.value.applying)
    }

    @Test
    fun a_view_that_cannot_apply_never_posts() = runTest {
        val vm = vm(listOf(ServerCapability.WEIGHTS)) { error("no post") }
        // Before the list says whether this token may apply, a tap does nothing.
        vm.apply(dev.pooltime.core.proto.ProjectWeight(project = "app", suggested = 3.0, suggestedClass = "heavy"))
        runCurrent()
        assertTrue(seen.none { it.first.method == HttpMethod.Post })
    }
}
