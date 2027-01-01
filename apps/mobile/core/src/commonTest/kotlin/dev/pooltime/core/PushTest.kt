package dev.pooltime.core

import dev.pooltime.core.fixtures.Fixtures
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.notify.NotifyCategory
import dev.pooltime.core.repo.NotificationPrefs
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.push.PushConfig
import dev.pooltime.core.push.PushProvider
import dev.pooltime.core.push.PushRegistrar
import dev.pooltime.core.push.PushStatus
import dev.pooltime.core.push.draws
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
import kotlinx.serialization.json.jsonObject
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertTrue

private const val REG = """{"token":"tok-1","platform":"android","prefs":{"needs_input":true,"finished":true,"reminders":true,"reminder_minutes":15,"draws":true,"clears":true}}"""

class PushTest {
    private val json = headersOf(HttpHeaders.ContentType, "application/json")
    private val creds = Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")
    private val calls = mutableListOf<String>()
    private var enabled = true
    private var registeredOnServer = 0
    private var pushRoute = true
    private var prefsRoute = true

    /** A server that keeps notification settings echoes them from `push/register`; an older one does not. */
    private var echoPrefs = true

    /** A server from before the capabilities keeps the settings but drops `draws` and `clears`. */
    private var keepsCaps = true

    private fun echo(body: String): String {
        val sent = FleetJson.parseToJsonElement(body).jsonObject["prefs"]?.jsonObject ?: return "null"
        return (if (keepsCaps) sent else kotlinx.serialization.json.JsonObject(sent - "draws" - "clears")).toString()
    }

    private class FakeProvider(var token: String?) : PushProvider {
        var asked: PushConfig? = null
        override val platform = "android"
        override suspend fun token(config: PushConfig): String? {
            asked = config
            return token
        }
    }

    /** Nobody is reached. */
    private var down = false

    private fun setup(store: MemoryStore = MemoryStore()): Triple<ConnectionRepository, SettingsRepository, Preferences> {
        val engine = MockEngine { req ->
            if (down) error("no way there")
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
                    respond(if (echoPrefs) """{"enabled":$enabled,"prefs":${echo(body)}}""" else """{"enabled":$enabled}""", HttpStatusCode.OK, json)
                }
                "/fleet/v1/push/prefs" ->
                    if (prefsRoute) {
                        respond("""{"prefs":${echo(body)}}""", HttpStatusCode.OK, json)
                    } else {
                        respond("""{"error":"this view registered no such device"}""", HttpStatusCode.NotFound, json)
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
        assertEquals(listOf("GET /fleet/v1/push", """POST /fleet/v1/push/register $REG"""), calls)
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
            listOf("GET /fleet/v1/push", """POST /fleet/v1/push/unregister {"token":"tok-1"}""", """POST /fleet/v1/push/register ${REG.replace("tok-1", "tok-2")}"""),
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

    /** Settings said that they were off, and the pushes went on until the app was started again. */
    @Test
    fun turned_off_without_a_connection_the_server_hears_it_later() = runTest {
        val (conn, settings, prefs) = setup()
        val reg = PushRegistrar(conn, settings, prefs, FakeProvider("tok-1"), backgroundScope, MutableStateFlow(null))
        reg.sync()
        calls.clear()
        reg.retry()
        assertEquals(emptyList(), calls, "nothing failed")
        settings.setNotifications(false)
        down = true
        reg.sync()
        assertIs<PushStatus.Failed>(reg.status.value)
        down = false
        reg.retry()
        assertEquals(listOf("""POST /fleet/v1/push/unregister {"token":"tok-1"}"""), calls)
        assertEquals(PushStatus.Off, reg.status.value)
        // What comes until then isn't drawn; what takes one away counts all the same.
        assertFalse(draws("needs_input", visible = false, on = false))
        assertFalse(draws("needs_input", visible = true, on = true))
        assertTrue(draws("needs_input", visible = false, on = true))
        assertTrue(draws("clear", visible = true, on = false))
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
        assertEquals(listOf("GET /fleet/v1/push", """POST /fleet/v1/push/register $REG"""), calls)
        assertEquals(PushStatus.Registered, again.status.value)
    }

    @Test
    fun register_sends_current_prefs() = runTest {
        val (conn, settings, prefs) = setup()
        settings.setNotify(NotificationPrefs(finished = false, reminderMinutes = 30))
        val reg = PushRegistrar(conn, settings, prefs, FakeProvider("tok-1"), backgroundScope, MutableStateFlow(null))
        reg.sync()
        assertEquals(
            """POST /fleet/v1/push/register {"token":"tok-1","platform":"android","prefs":{"needs_input":true,"finished":false,"reminders":true,"reminder_minutes":30,"draws":true,"clears":true}}""",
            calls.last(),
        )
    }

    @Test
    fun toggles_and_interval_round_trip_to_the_server() = runTest {
        val (conn, settings, prefs) = setup()
        val reg = PushRegistrar(conn, settings, prefs, FakeProvider("tok-1"), backgroundScope, MutableStateFlow(null))
        reg.sync()
        calls.clear()
        // A change goes to the server once; the same settings again send nothing.
        settings.setNotify(settings.settings.value.notify.copy(reminders = false))
        reg.sync()
        reg.sync()
        assertEquals(
            listOf(
                "GET /fleet/v1/push",
                """POST /fleet/v1/push/prefs {"token":"tok-1","prefs":{"needs_input":true,"finished":true,"reminders":false,"reminder_minutes":15,"draws":true,"clears":true}}""",
                "GET /fleet/v1/push",
            ),
            calls,
        )
        calls.clear()
        settings.setNotify(settings.settings.value.notify.copy(reminders = true, reminderMinutes = 5))
        reg.sync()
        assertEquals("""POST /fleet/v1/push/prefs {"token":"tok-1","prefs":{"needs_input":true,"finished":true,"reminders":true,"reminder_minutes":5,"draws":true,"clears":true}}""", calls.last())
        assertEquals(PushStatus.Registered, reg.status.value)
        // The settings survive a restart.
        assertEquals(NotificationPrefs(reminderMinutes = 5), SettingsRepository(prefs).settings.value.notify)
    }

    @Test
    fun a_device_the_server_does_not_know_registers_with_its_prefs() = runTest {
        val (conn, settings, prefs) = setup()
        val reg = PushRegistrar(conn, settings, prefs, FakeProvider("tok-1"), backgroundScope, MutableStateFlow(null))
        reg.sync()
        prefsRoute = false
        calls.clear()
        settings.setNotify(NotificationPrefs(finished = false))
        reg.sync()
        assertEquals(3, calls.size, "$calls")
        assertTrue(calls[1].startsWith("POST /fleet/v1/push/prefs"))
        assertTrue(calls[2].startsWith("POST /fleet/v1/push/register") && calls[2].contains(""""finished":false"""))
        assertEquals(PushStatus.Registered, reg.status.value)
    }

    @Test
    fun an_older_server_that_ignores_prefs_gets_them_once_it_keeps_them() = runTest {
        // A server from before notification settings: registers the token, ignores prefs, has no
        // `push/prefs`. Push still works; the settings are not marked as sent.
        echoPrefs = false
        prefsRoute = false
        val (conn, settings, prefs) = setup()
        val reg = PushRegistrar(conn, settings, prefs, FakeProvider("tok-1"), backgroundScope, MutableStateFlow(null))
        reg.sync()
        assertEquals(PushStatus.Registered, reg.status.value)
        assertEquals(listOf("GET /fleet/v1/push", """POST /fleet/v1/push/register $REG"""), calls)
        calls.clear()
        reg.sync()
        assertEquals(PushStatus.Registered, reg.status.value)
        assertEquals(listOf("GET /fleet/v1/push", """POST /fleet/v1/push/prefs {"token":"tok-1","prefs":{"needs_input":true,"finished":true,"reminders":true,"reminder_minutes":15,"draws":true,"clears":true}}""", """POST /fleet/v1/push/register $REG"""), calls)
        // The server upgrades (its row still has no prefs): the next sync sends them, then not again.
        echoPrefs = true
        prefsRoute = true
        calls.clear()
        reg.sync()
        assertEquals(listOf("GET /fleet/v1/push", """POST /fleet/v1/push/prefs {"token":"tok-1","prefs":{"needs_input":true,"finished":true,"reminders":true,"reminder_minutes":15,"draws":true,"clears":true}}"""), calls)
        calls.clear()
        reg.sync()
        assertEquals(listOf("GET /fleet/v1/push"), calls)
    }

    @Test
    fun a_register_that_echoes_prefs_marks_them_sent() = runTest {
        val (conn, settings, prefs) = setup()
        val reg = PushRegistrar(conn, settings, prefs, FakeProvider("tok-1"), backgroundScope, MutableStateFlow(null))
        reg.sync()
        calls.clear()
        // The 404 fallback re-registers; an upgraded server echoes, so nothing more is sent after.
        prefsRoute = false
        settings.setNotify(NotificationPrefs(finished = false))
        reg.sync()
        prefsRoute = true
        calls.clear()
        reg.sync()
        assertEquals(listOf("GET /fleet/v1/push"), calls)
    }

    @Test
    fun an_app_upgraded_from_before_prefs_sends_them_once() = runTest {
        val (conn, settings, prefs) = setup()
        // What the previous app version left: registered, no prefs sent.
        prefs.set("push.registered", "${creds.server}\ntok-1")
        registeredOnServer = 1
        val reg = PushRegistrar(conn, settings, prefs, FakeProvider("tok-1"), backgroundScope, MutableStateFlow(null))
        reg.sync()
        assertEquals(listOf("GET /fleet/v1/push", """POST /fleet/v1/push/prefs {"token":"tok-1","prefs":{"needs_input":true,"finished":true,"reminders":true,"reminder_minutes":15,"draws":true,"clears":true}}"""), calls)
    }

    @Test
    fun registers_draws_and_clears() = runTest {
        val (conn, settings, prefs) = setup()
        PushRegistrar(conn, settings, prefs, FakeProvider("tok-1"), backgroundScope, MutableStateFlow(null)).sync()
        val sent = FleetJson.parseToJsonElement(calls.last().substringAfter(" {").let { "{$it" }).jsonObject["prefs"]!!.jsonObject
        assertEquals("true", sent["draws"].toString())
        assertEquals("true", sent["clears"].toString())
        // iOS draws nothing itself (APNs shows alerts) but clears.
        val ios = object : PushProvider {
            override val platform = "ios"
            override suspend fun token(config: PushConfig): String? = "tok-1"
        }
        assertEquals(dev.pooltime.core.push.PushCaps(draws = false, clears = true), ios.caps)
    }

    @Test
    fun an_app_upgraded_to_draw_sends_its_capabilities_once() = runTest {
        val (conn, settings, prefs) = setup()
        // The previous version registered and kept its settings, without capabilities.
        prefs.set("push.registered", "${creds.server}\ntok-1")
        prefs.set("push.prefs", FleetJson.encodeToString(NotificationPrefs.serializer(), NotificationPrefs()))
        registeredOnServer = 1
        val reg = PushRegistrar(conn, settings, prefs, FakeProvider("tok-1"), backgroundScope, MutableStateFlow(null))
        reg.sync()
        assertEquals("""POST /fleet/v1/push/prefs {"token":"tok-1","prefs":{"needs_input":true,"finished":true,"reminders":true,"reminder_minutes":15,"draws":true,"clears":true}}""", calls.last())
        calls.clear()
        reg.sync()
        assertEquals(listOf("GET /fleet/v1/push"), calls)
    }

    @Test
    fun an_app_upgraded_before_its_server_sends_its_capabilities_once_the_server_keeps_them() = runTest {
        // The server is from before quiet push: it keeps the settings, drops draws and clears.
        keepsCaps = false
        val (conn, settings, prefs) = setup()
        prefs.set("push.registered", "${creds.server}\ntok-1")
        prefs.set("push.prefs", FleetJson.encodeToString(NotificationPrefs.serializer(), NotificationPrefs()))
        registeredOnServer = 1
        val reg = PushRegistrar(conn, settings, prefs, FakeProvider("tok-1"), backgroundScope, MutableStateFlow(null))
        val withCaps = """POST /fleet/v1/push/prefs {"token":"tok-1","prefs":{"needs_input":true,"finished":true,"reminders":true,"reminder_minutes":15,"draws":true,"clears":true}}"""
        reg.sync()
        assertEquals(withCaps, calls.last())
        // Not kept: sent again on the next start.
        calls.clear()
        reg.sync()
        assertEquals(listOf("GET /fleet/v1/push", withCaps), calls)
        // The server upgrades: kept, and not sent again.
        keepsCaps = true
        calls.clear()
        reg.sync()
        assertEquals(listOf("GET /fleet/v1/push", withCaps), calls)
        calls.clear()
        reg.sync()
        assertEquals(listOf("GET /fleet/v1/push"), calls)
    }

    @Test
    fun kept_all_compares_the_echoed_capabilities() {
        val caps = dev.pooltime.core.push.PushCaps(draws = false, clears = true)
        val obj = { s: String -> FleetJson.parseToJsonElement(s).jsonObject }
        assertTrue(dev.pooltime.core.push.keptAll(obj("""{"clears":true}"""), caps), "a false one is left out")
        assertTrue(!dev.pooltime.core.push.keptAll(obj("""{"needs_input":true}"""), caps))
        assertTrue(!dev.pooltime.core.push.keptAll(null, caps))
        assertTrue(dev.pooltime.core.push.keptAll(obj("{}"), null))
    }

    @Test
    fun interval_options_are_off_5_10_15_30_60() {
        assertEquals(listOf(5, 10, 15, 30, 60), NotificationPrefs.INTERVALS)
        val p = NotificationPrefs()
        assertEquals(15, p.reminderMinutes)
        assertEquals(null, p.copy(reminders = false).interval)
        assertEquals(15, p.interval)
        assertEquals(NotificationPrefs(reminders = false), p.withInterval(null))
        assertEquals(NotificationPrefs(reminderMinutes = 60), p.withInterval(60))
    }

    @Test
    fun category_maps_to_channel_and_group() {
        assertEquals(
            listOf("waiting" to "needs_input", "reminders" to "reminder", "finished" to "finished", "system" to "system"),
            NotifyCategory.entries.map { it.channel to it.key },
        )
        assertEquals(NotifyCategory.Finished, NotifyCategory.ofKey("finished"))
        assertEquals(NotifyCategory.NeedsInput, NotifyCategory.ofKey(null))
    }
}
