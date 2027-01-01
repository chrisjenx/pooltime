package dev.pooltime.core

import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsState
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.store.Preferences
import dev.pooltime.core.update.AppDownload
import dev.pooltime.core.update.AppUpdate
import dev.pooltime.core.update.AppUpdateUi
import dev.pooltime.core.update.AppUpdateUi.Step
import io.ktor.client.engine.mock.MockRequestHandleScope
import io.ktor.client.engine.mock.respond
import io.ktor.client.request.HttpRequestData
import io.ktor.client.request.HttpResponseData
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runTest
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class AppUpdateTest {
    private val apk = ByteArray((AppDownload.PART * 5 / 2).toInt()) { (it * 31 + it / 4096).toByte() }
    private val packages = FakePackages()
    private val store = MemoryStore()
    private val live = MutableStateFlow(SessionsState(link = Link.Live))
    private val asked = ArrayList<String>()

    private fun offer(version: String = "1.87.0", code: Long = 1_087_000, signer: String = "key") =
        """{"app":{"version":"$version","code":$code,"size":${apk.size},"signer":"$signer"},"preparing":false}"""

    private var answer = offer()

    /** What a part is answered with; null: as it should be. */
    private var instead: (MockRequestHandleScope.(HttpRequestData) -> HttpResponseData)? = null

    private fun MockRequestHandleScope.json(body: String, status: HttpStatusCode = HttpStatusCode.OK) =
        respond(body, status, headersOf(HttpHeaders.ContentType, "application/json"))

    private fun TestScope.update(): AppUpdate {
        val engine = testEngine(testScheduler) { req ->
            val what = req.url.encodedPath.substringAfter("/fleet/v1/")
            asked += what + (req.url.parameters["offset"]?.let { " $it" } ?: "")
            when {
                what == "app" -> if (answer == "404") json("""{"error":"no route"}""", HttpStatusCode.NotFound) else json(answer)
                else -> instead?.invoke(this, req) ?: run {
                    val from = req.url.parameters["offset"]!!.toInt()
                    val len = req.url.parameters["len"]!!.toInt()
                    respond(apk.copyOfRange(from, minOf(apk.size, from + len)), HttpStatusCode.OK, headersOf(FleetApi.FILE_SIZE_HEADER, "${apk.size}"))
                }
            }
        }
        val creds = CredentialStore(store).apply { save(Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "view")) }
        val on = StandardTestDispatcher(testScheduler)
        return AppUpdate(ConnectionRepository(creds) { s, _, t -> FleetApi(engine, s, t) }, Preferences(store), packages, live, CoroutineScope(on), on)
            .also { advanceUntilIdle() }
    }

    @Test
    fun onlyANewerAppThatCanGoOverThisOneIsOffered() = runTest {
        for ((says, offered) in listOf(
            offer() to true,
            offer("1.86.0", 1_086_000) to false,
            offer("1.85.0", 1_085_000) to false,
            // The app installed was built on a machine: another key.
            offer(signer = "release") to false,
            """{"app":null,"preparing":false}""" to false,
            "404" to false,
        )) {
            answer = says
            assertEquals(offered, update().ui.value != null, says)
        }
        assertTrue(asked.all { it == "app" }, "nothing is downloaded unasked: $asked")
    }

    @Test
    fun oneBeingFetchedIsAskedForAgainAndANewConnectionAsksAnew() = runTest {
        answer = """{"app":null,"preparing":true}"""
        val u = update()
        assertNull(u.ui.value)
        assertTrue(asked.size in 2..6, "$asked")
        answer = offer()
        live.value = SessionsState(link = Link.Reconnecting(null))
        advanceUntilIdle()
        live.value = SessionsState(link = Link.Live)
        advanceUntilIdle()
        assertEquals("1.87.0", u.ui.value?.app?.version)
    }

    @Test
    fun aTapDownloadsItAndItGoesToTheInstallerOnce() = runTest {
        val u = update()
        u.shown(true)
        u.update()
        advanceUntilIdle()
        assertIs<Step.Ready>(u.ui.value?.step)
        val file = assertNotNull(u.takeInstall())
        assertContentEquals(apk, packages.files[file.name])
        assertEquals(listOf("app", "app/1.87.0 0", "app/1.87.0 ${AppDownload.PART}", "app/1.87.0 ${2 * AppDownload.PART}"), asked)
        assertNull(u.takeInstall())
        // Android's dialog was dismissed: offered as before, and there at once. Also after a restart.
        for (again in listOf(u, update())) {
            assertEquals(Step.Offered, again.ui.value?.step)
            asked.clear()
            if (again !== u) again.shown(true)
            again.update()
            advanceUntilIdle()
            assertEquals(file.name, again.takeInstall()?.name)
            assertEquals(emptyList<String>(), asked)
        }
    }

    @Test
    fun itNeverOpensOverAnotherScreen() = runTest {
        val u = update()
        u.shown(true)
        u.update()
        u.shown(false)
        advanceUntilIdle()
        assertEquals(AppUpdateUi(u.ui.value!!.app), u.ui.value)
        u.shown(true)
        assertNull(u.takeInstall())
    }

    @Test
    fun whatIsNotAnUpdateIsNeverHandedOver() = runTest {
        for (says in listOf(NEXT.copy(signers = setOf("other")), NEXT.copy(id = "com.example.notes"), null, MINE, NEXT.copy(code = 1_088_000))) {
            packages.says = says
            val u = update()
            u.shown(true)
            u.update()
            advanceUntilIdle()
            assertEquals(Step.Failed(), u.ui.value?.step, "$says")
            assertNull(u.takeInstall())
            assertEquals(emptySet(), packages.files.keys, "it is deleted")
        }
    }

    @Test
    fun aLostConnectionGoesOnWhereItStopped() = runTest {
        val u = update()
        u.shown(true)
        instead = { req -> if (req.url.parameters["offset"] == "0") { val n = req.url.parameters["len"]!!.toInt(); respond(apk.copyOf(n), HttpStatusCode.OK, headersOf(FleetApi.FILE_SIZE_HEADER, "${apk.size}")) } else json("""{"error":"busy"}""", HttpStatusCode.ServiceUnavailable) }
        u.update()
        advanceUntilIdle()
        assertEquals(Step.Failed(), u.ui.value?.step)
        instead = null
        asked.clear()
        u.update()
        advanceUntilIdle()
        assertContentEquals(apk, packages.files[assertNotNull(u.takeInstall()).name])
        assertEquals("app/1.87.0 ${AppDownload.PART}", asked.first())
    }

    @Test
    fun aServerThatRestartedIsWaitedFor() = runTest {
        val u = update()
        u.shown(true)
        var refused = 2
        instead = { req ->
            val from = req.url.parameters["offset"]!!.toInt()
            val len = req.url.parameters["len"]!!.toInt()
            if (from > 0 && refused-- > 0) {
                json("""{"error":"gone"}""", HttpStatusCode.NotFound)
            } else {
                respond(apk.copyOfRange(from, from + len), HttpStatusCode.OK, headersOf(FleetApi.FILE_SIZE_HEADER, "${apk.size}"))
            }
        }
        u.update()
        advanceUntilIdle()
        assertContentEquals(apk, packages.files[assertNotNull(u.takeInstall()).name])
        // On another release by now: that one is offered instead.
        update().let {
            packages.files.clear()
            it.shown(true)
            instead = { json("""{"error":"gone"}""", HttpStatusCode.NotFound) }
            answer = offer("1.88.0", 1_088_000)
            it.update()
            advanceUntilIdle()
            assertEquals(AppUpdateUi(assertNotNull(it.ui.value).app), it.ui.value)
            assertEquals("1.88.0", it.ui.value?.app?.version)
        }
    }

    @Test
    fun putAwayWhileItComesNothingOpens() = runTest {
        val u = update()
        u.shown(true)
        u.update()
        u.hide()
        advanceUntilIdle()
        assertNull(u.takeInstall())
        assertEquals(true, u.ui.value?.hidden)
    }

    @Test
    fun putAwayItStaysAwayUntilTheNextVersion() = runTest {
        update().hide()
        val u = update()
        assertEquals(true, u.ui.value?.hidden)
        answer = offer("1.88.0", 1_088_000)
        assertEquals(false, update().ui.value?.hidden)
        // From the settings it comes back.
        u.update()
        assertEquals(false, u.ui.value?.hidden)
    }
}
