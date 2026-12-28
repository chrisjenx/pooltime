package dev.pooltime.core

import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.outbox.Delivery
import dev.pooltime.core.outbox.WaitsOn
import dev.pooltime.core.transcript.Item
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.sessions.OfflineMark
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.vm.SessionDetailViewModel
import io.ktor.client.engine.mock.respond
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import io.ktor.utils.io.ByteChannel
import io.ktor.utils.io.writeStringUtf8
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/**
 * An open session whose machine goes offline stays open, marked offline (then reconnecting once
 * the machine is back), keeps what is sent to it until then, and goes live again by itself when the snapshot lists the
 * same id in `sessions` again.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class OfflineSessionDetailTest {
    private val creds = Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")

    @AfterTest
    fun tearDown() = Dispatchers.resetMain()

    private val row = FleetSession(machine = "mini-2", sessionId = "s1", jobId = "s1", name = "watch the release channel", state = SessionState.Working)

    private fun snap(mini2Online: Boolean, live: Boolean) = Snapshot(
        machines = listOf(MachineInfo(name = "mini-1", online = true), MachineInfo(name = "mini-2", online = mini2Online)),
        sessions = listOf(FleetSession(machine = "mini-1", sessionId = "other", name = "other")) + if (live) listOf(row) else emptyList(),
        offlineSessions = if (live) emptyList() else listOf(row.copy(offlineSince = 1_000)),
    )

    @Test
    fun anOpenSessionWaitsOfflineAndGoesLiveAgainByItself() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val snaps = ArrayDeque(listOf(snap(mini2Online = false, live = false), snap(mini2Online = true, live = false), snap(mini2Online = true, live = true)))
        val sent = mutableListOf<String>()
        val engine = testEngine(testScheduler) { req ->
            val path = req.url.encodedPath
            when {
                // The stream starts with a snapshot and stays quiet: the test starts it anew for the next.
                path.endsWith("/events") -> {
                    val stream = ByteChannel(autoFlush = true)
                    stream.writeStringUtf8("event: snapshot\ndata: ${FleetJson.encodeToString(Snapshot.serializer(), snaps.removeFirst())}\n\n")
                    respond(stream, HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "text/event-stream"))
                }
                path.endsWith("/transcript") -> awaitCancellation()
                else -> {
                    sent += path
                    respond("""{"machine":"mini-2","result":{"ok":true}}""", HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "application/json"))
                }
            }
        }
        val store = CredentialStore(MemoryStore()).apply { save(creds) }
        val conn = ConnectionRepository(store) { s, _, t -> FleetApi(engine, s, t) }
        val repo = SessionsRepository(conn, backgroundScope)
        val vm = SessionDetailViewModel("s1", repo, conn, DraftStore(testDriver(), backgroundScope), compute = StandardTestDispatcher(testScheduler))
        val messages = mutableListOf<String>()
        backgroundScope.launch { vm.messages.collect { messages += it } }

        // Its machine is offline: the session stays open, marked, and nothing is sent or followed.
        repo.start()
        advanceTimeBy(1_000)
        advanceUntilIdle()
        assertEquals(OfflineMark("mini-2", 1_000, reconnecting = false), vm.ui.value.offline)
        assertEquals("s1", vm.ui.value.session?.sessionId)
        assertFalse(vm.ui.value.gone)
        assertFalse(vm.transcript.value.working)
        vm.onComposer("are you there?", 14)
        vm.sendReply()
        vm.stop()
        advanceUntilIdle()
        assertEquals(emptyList(), sent)
        assertTrue(messages.isNotEmpty() && messages.all { it.startsWith("mini-2 is offline since ") && it.endsWith("reconnects when it's back") }, "$messages")
        // The message is kept and says why it waits.
        assertEquals("", vm.ui.value.reply)
        fun kept() = vm.transcript.value.items.filterIsInstance<Item.UserText>().mapNotNull { it.kept?.delivery }
        assertEquals(listOf<Delivery>(Delivery.Waiting(WaitsOn.Machine("mini-2"))), kept())
        // Long past the grace for a missing session: an offline one is not gone.
        advanceTimeBy(60_000)
        advanceUntilIdle()
        assertFalse(vm.ui.value.gone)

        // The machine is back, the session not listed again yet: reconnecting.
        repo.stop()
        repo.start()
        advanceTimeBy(1_000)
        advanceUntilIdle()
        assertEquals(true, vm.ui.value.offline?.reconnecting)

        // Listed again under the same id: live, still open, the transcript followed, the kept message goes.
        repo.stop()
        repo.start()
        advanceTimeBy(1_000)
        advanceUntilIdle()
        assertNull(vm.ui.value.offline)
        assertEquals("s1", vm.ui.value.session?.sessionId)
        assertFalse(vm.ui.value.gone)
        // By itself, and once.
        assertEquals(listOf("/fleet/v1/sessions/s1/reply"), sent)
        assertEquals(1, kept().size)
    }
}
