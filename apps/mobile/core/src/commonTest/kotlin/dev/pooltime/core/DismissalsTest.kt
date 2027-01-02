package dev.pooltime.core

import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.NeedsYou
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.ProfileFilterStore
import dev.pooltime.core.repo.UpdateNoticeStore
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.sessions.Group
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryFileCache
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.store.Preferences
import dev.pooltime.core.vm.SessionDetailViewModel
import dev.pooltime.core.vm.SessionsViewModel
import io.ktor.client.engine.mock.respond
import io.ktor.client.engine.mock.toByteArray
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpMethod
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull

/** A dismissed flag goes at once, waits 5 seconds for an Undo and is then sent, whatever is on screen. */
@OptIn(ExperimentalCoroutinesApi::class)
class DismissalsTest {
    private val creds = Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")
    private val flag = NeedsYou("Plug in your iPhone", since = 5)
    private val row = FleetSession(machine = "mini-1", sessionId = "s1", jobId = "s1", name = "device tests", state = SessionState.Working, needsYou = flag)

    @AfterTest
    fun tearDown() = Dispatchers.resetMain()

    /** A fleet with [listed] in it that answers a dismissal with [answer]. */
    private inner class Fleet(private val scope: TestScope, cached: Boolean = false) {
        var listed = Snapshot(machines = listOf(MachineInfo(name = "mini-1", online = true)), sessions = listOf(row))
        var answer = HttpStatusCode.OK to """{"machine":"mini-1","result":{"ok":true}}"""
        val sent = mutableListOf<String>()
        val json = headersOf(HttpHeaders.ContentType, "application/json")
        private val engine = testEngine(scope.testScheduler) { req ->
            val path = req.url.encodedPath
            when {
                path.endsWith("/events") || path.endsWith("/transcript") -> awaitCancellation()
                req.method == HttpMethod.Get -> respond(FleetJson.encodeToString(Snapshot.serializer(), listed), HttpStatusCode.OK, json)
                else -> {
                    sent += path + " " + req.body.toByteArray().decodeToString()
                    respond(answer.second, answer.first, json)
                }
            }
        }
        private val store = CredentialStore(MemoryStore()).apply { save(creds) }
        private val conn = ConnectionRepository(store) { s, _, t -> FleetApi(engine, s, t) }
        private val cache = MemoryFileCache().apply { if (cached) write("snapshot.json", FleetJson.encodeToString(Snapshot.serializer(), listed)) }
        val repo = SessionsRepository(conn, scope.backgroundScope, cache = cache, clock = { scope.testScheduler.currentTime })
        val refused = mutableListOf<String>()

        init {
            Dispatchers.setMain(StandardTestDispatcher(scope.testScheduler))
            scope.backgroundScope.launch { repo.dismissals.refused.collect { refused += it } }
        }

        val shown get() = repo.state.value.snapshot!!.sessions.single().needsYou
        val held get() = repo.dismissals.held.value

        suspend fun report(vararg s: FleetSession) {
            listed = listed.copy(sessions = s.toList())
            repo.refresh()
            scope.runCurrent()
        }

        fun detail() = SessionDetailViewModel(
            "s1", repo, conn, DraftStore(testDriver(), scope.backgroundScope), compute = StandardTestDispatcher(scope.testScheduler),
        ).also { scope.runCurrent() }

        fun list() = SessionsViewModel(repo, ProfileFilterStore(Preferences(MemoryStore()), MutableStateFlow(null)), UpdateNoticeStore(Preferences(MemoryStore()))).also { scope.runCurrent() }
    }

    private val call = """/fleet/v1/sessions/s1/needs-you {"dismiss":true,"since":5}"""

    @Test
    fun dismissCallsTheServer() = runTest {
        val f = Fleet(this)
        f.report(row)
        val vm = f.detail()
        assertEquals(flag, vm.ui.value.session?.needsYou)
        vm.dismissFlag()
        runCurrent()
        // Off the screen at once, sent once the 5 seconds are over.
        assertNull(vm.ui.value.session?.needsYou)
        assertEquals(flag, vm.dismissed.value?.flag)
        advanceTimeBy(4_900)
        assertEquals(emptyList(), f.sent)
        advanceTimeBy(200)
        runCurrent()
        assertEquals(listOf(call), f.sent)
        assertNull(vm.dismissed.value)
        // The server's next report may still have it.
        f.report(row)
        assertNull(f.shown)
        advanceTimeBy(60_000)
        assertEquals(1, f.sent.size)
        assertEquals(emptyList(), f.refused)
    }

    @Test
    fun undoBringsItBackAndSendsNothing() = runTest {
        val f = Fleet(this)
        f.report(row)
        val vm = f.detail()
        vm.dismissFlag()
        advanceTimeBy(4_000)
        vm.undoDismiss()
        runCurrent()
        assertEquals(flag, vm.ui.value.session?.needsYou)
        assertNull(vm.dismissed.value)
        advanceTimeBy(60_000)
        assertEquals(emptyList(), f.sent)
    }

    @Test
    fun undoWorksOnTheDevicesOwnCopyToo() = runTest {
        // Dismissed before the server's first snapshot.
        val f = Fleet(this, cached = true)
        f.repo.dismissals.dismiss(row, this@runTest)
        runCurrent()
        assertNull(f.shown)
        f.repo.dismissals.undo(this@runTest)
        runCurrent()
        assertEquals(flag, f.shown)
    }

    @Test
    fun leavingSendsItAtOnceAndOnce() = runTest {
        val f = Fleet(this)
        f.report(row)
        val vm = f.detail()
        vm.dismissFlag()
        runCurrent()
        vm.sendDismissed()
        // Too late to take back.
        vm.undoDismiss()
        runCurrent()
        assertEquals(listOf(call), f.sent)
        vm.sendDismissed()
        advanceTimeBy(60_000)
        assertEquals(1, f.sent.size)
    }

    @Test
    fun aRefusalBringsItBackAndSaysWhy() = runTest {
        val f = Fleet(this)
        f.answer = HttpStatusCode.InternalServerError to """{"error":"that couldn't be saved: disk full"}"""
        f.report(row)
        f.repo.dismissals.dismiss(row, this@runTest)
        runCurrent()
        assertNull(f.shown)
        advanceTimeBy(5_100)
        runCurrent()
        assertEquals(flag, f.shown)
        assertEquals(listOf("that couldn't be saved: disk full"), f.refused)
    }

    @Test
    fun aFlagThatWentOrChangedMeanwhileIsNotDismissed() = runTest {
        val f = Fleet(this)
        val other = flag.copy(what = "Unlock the iPad", since = 9)
        for (now in listOf(null, other)) {
            f.report(row)
            f.repo.dismissals.dismiss(row, this@runTest)
            runCurrent()
            f.report(row.copy(needsYou = now))
            assertNull(f.held)
            assertEquals(now, f.shown)
            advanceTimeBy(60_000)
        }
        assertEquals(emptyList(), f.sent)
        // Blocking its session meanwhile, or its script ended, it is the same flag.
        f.report(row)
        f.repo.dismissals.dismiss(row, this@runTest)
        runCurrent()
        f.report(row.copy(needsYou = flag.copy(blocked = true, ended = true)))
        assertNull(f.shown)
        advanceTimeBy(5_100)
        runCurrent()
        assertEquals(1, f.sent.size)
    }

    @Test
    fun anotherDismissalSendsTheOneBefore() = runTest {
        val f = Fleet(this)
        val second = row.copy(sessionId = "s2", jobId = "s2", name = "push setup")
        f.report(row, second)
        f.repo.dismissals.dismiss(row, this@runTest)
        runCurrent()
        f.repo.dismissals.dismiss(second, this@runTest)
        runCurrent()
        assertEquals(listOf(call), f.sent)
        assertEquals("s2", f.held?.sessionId)
        advanceTimeBy(5_100)
        runCurrent()
        assertEquals(2, f.sent.size)
    }

    @Test
    fun theListPutsItBackWhereItsWorkIs() = runTest {
        val f = Fleet(this)
        f.report(row)
        val vm = f.list()
        assertEquals(listOf(Group.NeedsInput), vm.ui.value.sections.map { it.group })
        vm.dismissFlag(vm.ui.value.sections.single().sessions.single())
        runCurrent()
        assertEquals(listOf(Group.Working), vm.ui.value.sections.map { it.group })
        assertEquals(0, vm.ui.value.counts.blocked)
        assertNotNull(vm.dismissed.value)
        // Only the screen it was dismissed on offers the Undo.
        assertNull(f.detail().dismissed.value)
        vm.undoDismiss()
        runCurrent()
        assertEquals(1, vm.ui.value.counts.blocked)
    }

    @Test
    fun anOfflineSessionsFlagCanBeDismissed() = runTest {
        val f = Fleet(this)
        f.listed = f.listed.copy(sessions = emptyList(), offlineSessions = listOf(row.copy(offlineSince = 3)))
        f.repo.refresh()
        val vm = f.detail()
        assertEquals(flag, vm.ui.value.session?.needsYou)
        vm.dismissFlag()
        runCurrent()
        assertNull(vm.ui.value.session?.needsYou)
        vm.sendDismissed()
        runCurrent()
        assertEquals(listOf(call), f.sent)
    }
}
