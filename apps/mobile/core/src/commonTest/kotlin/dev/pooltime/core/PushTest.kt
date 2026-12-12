package dev.pooltime.core

import dev.pooltime.core.fixtures.Fixtures
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.push.PushConfig
import dev.pooltime.core.push.PushProvider
import dev.pooltime.core.push.PushRegistrar
import dev.pooltime.core.push.PushStatus
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.SettingsRepository
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.store.Preferences
import io.ktor.client.engine.mock.MockEngine
import io.ktor.client.engine.mock.respond
import io.ktor.client.engine.mock.toByteArray
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.test.runTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertIs
import kotlin.test.assertTrue

class PushTest {
    private val json = headersOf(HttpHeaders.ContentType, "application/json")
    private val creds = Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")
    private val calls = mutableListOf<String>()
    private var enabled = true
    private var registeredOnServer = 0
    private var pushRoute = true

    private class FakeProvider(var token: String?) : PushProvider {
        var asked: PushConfig? = null
        override val platform = "android"
        override suspend fun token(config: PushConfig): String? {
            asked = config
            return token
        }
    }

    private fun setup(store: MemoryStore = MemoryStore()): Triple<ConnectionRepository, SettingsRepository, Preferences> {
        val engine = MockEngine { req ->
            val body = req.body.toByteArray().decodeToString()
            calls += "${req.method.value} ${req.url.encodedPath} $body".trim()
            when (req.url.encodedPath) {
                "/fleet/v1/push" ->
                    if (pushRoute) {
                        respond("""{"enabled":$enabled,"events":["needs_input"],"android":null,"registered":$registeredOnServer}""", HttpStatusCode.OK, json)
                    } else {
                        respond("""{"error":"not found"}""", HttpStatusCode.NotFound, json)
                    }
                "/fleet/v1/push/register" -> {
                    registeredOnServer++
                    respond("""{"enabled":$enabled}""", HttpStatusCode.OK, json)
                }
                else -> respond("""{"ok":true}""", HttpStatusCode.OK, json)
            }
        }
        CredentialStore(store).save(creds)
        val conn = ConnectionRepository(CredentialStore(store)) { s, _, t -> FleetApi(engine, s, t) }
        val prefs = Preferences(store)
        return Triple(conn, SettingsRepository(prefs), prefs)
    }

    @Test
    fun the_fixture_from_the_server_parses() {
        val c = FleetJson.decodeFromString(PushConfig.serializer(), Fixtures.pushConfigJson)
        assertTrue(c.enabled)
        assertEquals("pooltime-example", c.android!!.projectId)
        assertEquals(listOf("needs_input", "finished"), c.events)
    }

    @Test
    fun registers_once_and_not_again_after_a_restart() = runTest {
        val store = MemoryStore()
        val (conn, settings, prefs) = setup(store)
        val provider = FakeProvider("tok-1")
        val reg = PushRegistrar(conn, settings, prefs, provider, backgroundScope, MutableStateFlow(null))
        reg.sync()
        assertEquals(PushStatus.Registered, reg.status.value)
        assertEquals(listOf("GET /fleet/v1/push", """POST /fleet/v1/push/register {"token":"tok-1","platform":"android"}"""), calls)
        calls.clear()
        // The app again (same storage): the server already has this token.
        val again = PushRegistrar(conn, settings, prefs, provider, backgroundScope, MutableStateFlow(null))
        again.sync()
        assertEquals(listOf("GET /fleet/v1/push"), calls)
    }

    @Test
    fun a_new_token_replaces_the_old_one() = runTest {
        val (conn, settings, prefs) = setup()
        val tokens = MutableStateFlow<String?>(null)
        val reg = PushRegistrar(conn, settings, prefs, FakeProvider("tok-1"), backgroundScope, tokens)
        reg.sync()
        calls.clear()
        tokens.value = "tok-2"
        reg.sync()
        assertEquals(
            listOf("GET /fleet/v1/push", """POST /fleet/v1/push/unregister {"token":"tok-1"}""", """POST /fleet/v1/push/register {"token":"tok-2","platform":"android"}"""),
            calls,
        )
    }

    @Test
    fun turning_notifications_off_unregisters_and_leaving_does_too() = runTest {
        val (conn, settings, prefs) = setup()
        val reg = PushRegistrar(conn, settings, prefs, FakeProvider("tok-1"), backgroundScope, MutableStateFlow(null))
        reg.sync()
        calls.clear()
        settings.setNotifications(false)
        reg.sync()
        assertEquals(listOf("""POST /fleet/v1/push/unregister {"token":"tok-1"}"""), calls)
        assertEquals(PushStatus.Off, reg.status.value)
        settings.setNotifications(true)
        reg.sync()
        calls.clear()
        reg.unregisterNow()
        assertEquals(listOf("""POST /fleet/v1/push/unregister {"token":"tok-1"}"""), calls)
    }

    @Test
    fun without_firebase_on_the_device_it_says_so_and_registers_nothing() = runTest {
        val (conn, settings, prefs) = setup()
        val reg = PushRegistrar(conn, settings, prefs, FakeProvider(null), backgroundScope, MutableStateFlow(null))
        reg.sync()
        assertEquals(PushStatus.Unavailable, reg.status.value)
        assertEquals(listOf("GET /fleet/v1/push"), calls)
    }

    @Test
    fun a_server_without_push_still_gets_the_token_for_later() = runTest {
        enabled = false
        val (conn, settings, prefs) = setup()
        val reg = PushRegistrar(conn, settings, prefs, FakeProvider("tok-1"), backgroundScope, MutableStateFlow(null))
        reg.sync()
        assertIs<PushStatus.ServerOff>(reg.status.value)
        assertTrue(calls.any { it.startsWith("POST /fleet/v1/push/register") })
    }

    @Test
    fun an_older_server_without_push_is_not_an_error() = runTest {
        pushRoute = false
        val (conn, settings, prefs) = setup()
        val reg = PushRegistrar(conn, settings, prefs, FakeProvider("tok-1"), backgroundScope, MutableStateFlow(null))
        reg.sync()
        assertEquals(PushStatus.ServerTooOld, reg.status.value)
        assertEquals(listOf("GET /fleet/v1/push"), calls)
    }

    @Test
    fun registers_again_when_the_server_has_no_device_for_this_view() = runTest {
        val store = MemoryStore()
        val (conn, settings, prefs) = setup(store)
        val provider = FakeProvider("tok-1")
        PushRegistrar(conn, settings, prefs, provider, backgroundScope, MutableStateFlow(null)).sync()
        // The server lost it (dropped as unregistered, a restored database...).
        registeredOnServer = 0
        calls.clear()
        val again = PushRegistrar(conn, settings, prefs, provider, backgroundScope, MutableStateFlow(null))
        again.sync()
        assertEquals(listOf("GET /fleet/v1/push", """POST /fleet/v1/push/register {"token":"tok-1","platform":"android"}"""), calls)
        assertEquals(PushStatus.Registered, again.status.value)
    }
}
