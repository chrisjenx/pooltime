package dev.pooltime.core

import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.push.InUse
import dev.pooltime.core.repo.SessionsState
import io.ktor.client.engine.mock.respond
import io.ktor.client.engine.mock.toByteArray
import io.ktor.http.HttpStatusCode
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlin.test.Test
import kotlin.test.assertEquals

@OptIn(ExperimentalCoroutinesApi::class)
class InUseTest {
    @Test
    fun itSaysSoWhileItIsOpenAndOnceWhenItIsLeft() = runTest {
        val said = mutableListOf<String>()
        var fails = false
        val engine = testEngine(testScheduler) { req ->
            assertEquals("/fleet/v1/presence", req.url.encodedPath)
            val body = Json.parseToJsonElement(req.body.toByteArray().decodeToString()).jsonObject
            assertEquals("true 0", "${body["app"]} ${body["idle_ms"]}")
            assertEquals(true, body.getValue("view").jsonPrimitive.content.startsWith("app-"))
            said += body.getValue("focused").jsonPrimitive.content
            respond("", if (fails) HttpStatusCode.InternalServerError else HttpStatusCode.NoContent)
        }
        val api = FleetApi(engine, "https://fleet.example.lan:3470", "ptf_t")
        val fleet = MutableStateFlow(SessionsState(Snapshot()))
        val open = MutableStateFlow(true)
        InUse(fleet, backgroundScope, open) { api }.start()
        fun after(ms: Long): List<String> {
            advanceTimeBy(ms)
            runCurrent()
            return said.toList().also { said.clear() }
        }
        // An older server would take it for a view at a computer.
        assertEquals(emptyList(), after(InUse.EVERY_MS * 3))
        fleet.value = SessionsState(Snapshot(serverCapabilities = listOf(ServerCapability.APP_PRESENCE)))
        assertEquals(listOf("true"), after(10))
        assertEquals(listOf("true", "true"), after(InUse.EVERY_MS * 2))
        open.value = false
        assertEquals(listOf("false"), after(10))
        assertEquals(emptyList(), after(InUse.EVERY_MS * 3))
        // One that fails stops none of the next.
        fails = true
        open.value = true
        assertEquals(listOf("true", "true"), after(InUse.EVERY_MS + 10))
    }
}
