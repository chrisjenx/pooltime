package dev.pooltime.core

import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.transcript.Item
import dev.pooltime.core.vm.SessionDetailViewModel
import io.ktor.client.engine.mock.respond
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue

/**
 * A reply sent from the phone is in one place at a time: in the composer while it sends, then a
 * pending bubble once the server took it; a failed send never leaves the composer.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class PendingReplyTest {
    private val creds = Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")

    @AfterTest
    fun tearDown() = Dispatchers.resetMain()

    private fun vm(scope: kotlinx.coroutines.CoroutineScope, engine: io.ktor.client.engine.HttpClientEngine, compute: kotlinx.coroutines.CoroutineDispatcher): SessionDetailViewModel {
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(store) { s, _, t -> FleetApi(engine, s, t) }
        return SessionDetailViewModel("s1", SessionsRepository(conn, scope), conn, DraftStore(testDriver(), scope), compute = compute)
    }

    @Test
    fun aSentReplyShowsAsPendingOnceTheServerTookIt() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val engine = testEngine(testScheduler) {
            respond("""{"machine":"mini-1","result":{"ok":true}}""", HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "application/json"))
        }
        val vm = vm(backgroundScope, engine, StandardTestDispatcher(testScheduler))
        vm.onComposer("Also rename the tab", 19)
        vm.sendReply()
        advanceUntilIdle()
        val last = vm.transcript.first { it.items.isNotEmpty() }.items.last()
        assertTrue(last is Item.UserText && last.pending && last.text == "Also rename the tab", "$last")
        assertEquals(1, vm.transcript.value.rows.size)
        assertEquals("", vm.ui.value.reply)
    }

    @Test
    fun whileSendingTheReplyStaysInTheComposerOnly() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val answer = CompletableDeferred<Unit>()
        val engine = testEngine(testScheduler) {
            answer.await()
            respond("""{"machine":"mini-1","result":{"ok":true}}""", HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "application/json"))
        }
        val vm = vm(backgroundScope, engine, StandardTestDispatcher(testScheduler))
        vm.onComposer("Also rename the tab", 19)
        vm.sendReply()
        // The server has not answered yet (no time passes, so the send does not time out).
        runCurrent()
        assertTrue(vm.transcript.value.items.none { it is Item.UserText && it.pending })
        assertEquals("Also rename the tab", vm.ui.value.reply)
        answer.complete(Unit)
        advanceUntilIdle()
        val last = vm.transcript.first { it.items.isNotEmpty() }.items.last()
        assertTrue(last is Item.UserText && last.pending && last.text == "Also rename the tab", "$last")
        assertEquals("", vm.ui.value.reply)
    }

    @Test
    fun aFailedSendShowsNoPendingBubbleAndKeepsTheDraft() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val engine = testEngine(testScheduler) {
            respond("""{"error":"machine offline"}""", HttpStatusCode.BadGateway, headersOf(HttpHeaders.ContentType, "application/json"))
        }
        val vm = vm(backgroundScope, engine, StandardTestDispatcher(testScheduler))
        vm.onComposer("Also rename the tab", 19)
        vm.sendReply()
        advanceUntilIdle()
        assertTrue(vm.transcript.value.items.none { it is Item.UserText && it.pending })
        assertEquals("Also rename the tab", vm.ui.value.reply)
    }
}
