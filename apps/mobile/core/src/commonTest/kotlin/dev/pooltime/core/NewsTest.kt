package dev.pooltime.core

import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.notify.Notifier
import dev.pooltime.core.notify.WaitingAlert
import dev.pooltime.core.notify.WaitingNotifications
import dev.pooltime.core.notify.alertOf
import dev.pooltime.core.proto.Activity
import dev.pooltime.core.proto.ActivityKind
import dev.pooltime.core.proto.Automated
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.Moving
import dev.pooltime.core.proto.NeedsYou
import dev.pooltime.core.proto.SessionNews
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.NewsReader
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.repo.SessionsState
import dev.pooltime.core.repo.openNews
import dev.pooltime.core.repo.saysNews
import dev.pooltime.core.sessions.Filter
import dev.pooltime.core.sessions.Group
import dev.pooltime.core.sessions.NewsLine
import dev.pooltime.core.sessions.ViewMode
import dev.pooltime.core.sessions.asListed
import dev.pooltime.core.sessions.counts
import dev.pooltime.core.sessions.groupOf
import dev.pooltime.core.sessions.newsLine
import dev.pooltime.core.sessions.summary
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryStore
import io.ktor.client.engine.mock.respond
import io.ktor.client.engine.mock.toByteArray
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpMethod
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import io.ktor.utils.io.ByteChannel
import io.ktor.utils.io.writeStringUtf8
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

private const val NEWS = "The test build is on your phone, you can try it now"

/** What a session last told its owner: on its row, when it counts as seen, and what the server hears. */
@OptIn(ExperimentalCoroutinesApi::class)
class NewsTest {
    private val news = SessionNews(NEWS, at = 100)
    private val row = FleetSession(machine = "mini-1", sessionId = "s1", name = "photo upload", state = SessionState.Working, detail = "Writing the upload retry", news = news)

    private fun FleetSession.doing(kind: ActivityKind, label: String) = copy(activity = Activity(kind, label))
    private fun FleetSession.seen() = copy(news = news!!.copy(seen = true))

    // The row

    @Test
    fun everyKindOfRow() {
        val waits = row.doing(ActivityKind.Background, "waiting on 2 subagents")
        val asks = row.copy(state = SessionState.Blocked, needs = "Which bundle id?")
        val flagged = row.copy(needsYou = NeedsYou("Plug in your iPhone"))
        val board = row.copy(board = dev.pooltime.core.board.BoardInfo("shop", 2, "v1", "/home/user/board.json", live = true))
        val own = NewsLine("", NEWS, unseen = true, under = false)
        val extra = own.copy(under = true)
        val cases = listOf(
            row to own,
            row.seen() to own.copy(unseen = false),
            row.copy(news = null) to null,
            row.copy(news = news.copy(text = "  ")) to null,
            row.copy(news = news.copy(text = "one\n  two")) to own.copy(text = "one two"),
            waits to own.copy(lead = "waiting on 2 subagents · "),
            waits.seen() to own.copy(lead = "waiting on 2 subagents · ", unseen = false),
            row.doing(ActivityKind.Idle, "idle") to own,
            row.copy(state = SessionState.Done) to own,
            // What needs the owner keeps the row's line; seen news gives way to it.
            asks to extra, asks.seen() to null,
            flagged to extra, flagged.seen() to null,
            board to extra, board.seen() to null,
            row.copy(moving = Moving(to = "mini-2", from = "mini-1")) to extra,
            row.copy(automated = Automated()) to null,
        )
        for ((s, line) in cases) assertEquals(line, newsLine(s, ViewMode.State), "$s")
        assertEquals("working · ", newsLine(row, ViewMode.Folder)?.lead?.lowercase())
    }

    /** At a permission prompt, and with news told before or beside it (by a subagent, say). */
    private val prompted = row.copy(state = SessionState.Blocked, status = SessionStatus.Waiting, needs = "approve Bash: git push", waitingFor = "permission prompt", promptHooks = listOf("p1"))

    @Test
    fun aPermissionPromptIsWhatWaitsAndTheNewsGoesUnderIt() {
        assertEquals(Group.NeedsInput, groupOf(prompted))
        for (mode in ViewMode.entries) {
            assertEquals("approve Bash: git push", summary(asListed(prompted, mode)))
            assertEquals(NewsLine("", NEWS, unseen = true, under = true), newsLine(prompted, mode))
            assertNull(newsLine(prompted.seen(), mode))
        }
        val all = counts(Snapshot(sessions = listOf(prompted)))
        assertEquals(1 to 1, all.blocked to all.news)
        val alert = alertOf(prompted)
        assertEquals("Asks for a permission: Bash", alert.body, "and nothing of its news or its command")
        assertEquals("photo upload needs you", alert.cue)
    }

    @Test
    fun theWordIdleGoesOnlyUnderItsHeader() {
        val idle = row.copy(news = null, detail = null).doing(ActivityKind.Idle, "idle")
        assertEquals("", summary(asListed(idle, ViewMode.State)))
        assertEquals("Merged", summary(asListed(idle.copy(detail = "Merged"), ViewMode.State)))
        assertEquals("idle", summary(asListed(idle, ViewMode.Folder)))
        assertEquals("idle", summary(asListed(idle.copy(pinned = true), ViewMode.State)))
        val waits = row.doing(ActivityKind.Background, "waiting on 2 subagents")
        assertEquals(summary(waits), summary(asListed(waits, ViewMode.State)))
    }

    @Test
    fun unseenNewsIsCountedAndSearchFindsIt() {
        val all = listOf(row, row.seen(), row.copy(news = null), row.copy(state = SessionState.Blocked), row.copy(automated = Automated()))
        assertEquals(2, counts(Snapshot(sessions = all)).news)
        assertEquals(3, counts(Snapshot(sessions = all, offlineSessions = listOf(row, row.seen()))).news)
        assertTrue(Filter.parse("test build").matches(row))
        assertFalse(Filter.parse("test build").matches(row.copy(news = null)))
    }

    @Test
    fun onAnOfflineMachineUnseenNewsStaysUnderWhereItIs() {
        assertEquals(NewsLine("", NEWS, unseen = true, under = true), newsLine(row, ViewMode.State, away = true))
        assertNull(newsLine(row.seen(), ViewMode.State, away = true))
    }

    @Test
    fun anOlderServerSendsNone() {
        val s = FleetJson.decodeFromString(FleetSession.serializer(), """{"machine":"m","session_id":"s","state":"working"}""")
        assertNull(s.news)
        val with = FleetJson.decodeFromString(FleetSession.serializer(), """{"machine":"m","session_id":"s","state":"working","news":{"text":"a","at":1796071376760123,"seen":false}}""")
        assertEquals(SessionNews("a", 1796071376760123), with.news)
    }

    @Test
    fun theConversationSaysItWhenEveryPartIsInView() {
        assertTrue(saysNews(listOf("Done. **The test build** is on\nyour phone, you can try it now."), NEWS))
        assertFalse(saysNews(listOf("The test build is on your phone"), NEWS))
        assertTrue(saysNews(listOf("first thing", "and the second thing"), "second thing · first thing"))
        assertFalse(saysNews(listOf("second thing"), "second thing · first thing"))
        assertFalse(saysNews(emptyList(), NEWS))
    }

    // Seen

    private inner class Fleet(private val scope: TestScope) {
        val sent = mutableListOf<String>()
        var refuse = false
        private val stream = ByteChannel(autoFlush = true)
        private val engine = testEngine(scope.testScheduler) { req ->
            val json = headersOf(HttpHeaders.ContentType, "application/json")
            when {
                req.url.encodedPath.endsWith("/events") -> respond(stream, HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "text/event-stream"))
                req.method == HttpMethod.Post -> {
                    sent += req.url.encodedPath.substringAfter("/fleet/v1") + " " + req.body.toByteArray().decodeToString()
                    if (refuse) respond("""{"error":"no"}""", HttpStatusCode.InternalServerError, json)
                    else respond("""{"machine":"mini-1","result":{"ok":true}}""", HttpStatusCode.OK, json)
                }
                else -> respond("{}", HttpStatusCode.NotFound, json)
            }
        }
        private val store = CredentialStore(MemoryStore()).apply { save(Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "admin")) }
        val repo = SessionsRepository(ConnectionRepository(store) { s, _, t -> FleetApi(engine, s, t) }, scope.backgroundScope, clock = { scope.testScheduler.currentTime })
        val reader = NewsReader(repo, scope.backgroundScope) { scope.testScheduler.currentTime }

        init {
            repo.start()
            reader.front(true)
        }

        suspend fun lists(vararg s: FleetSession) {
            stream.writeStringUtf8("event: snapshot\ndata: ${FleetJson.encodeToString(Snapshot.serializer(), Snapshot(sessions = s.toList()))}\n\n")
            scope.testScheduler.runCurrent()
        }

        val shown get() = repo.state.value.snapshot!!.sessions.single().news
    }

    private fun call(at: Long = 100) = """/sessions/s1/news {"seen":$at}"""

    @Test
    fun aTouchCountsOnceItWasThereFiveSeconds() = runTest {
        val f = Fleet(this)
        f.lists(row)
        f.reader.shows("row", "s1", 100)
        advanceTimeBy(4_999)
        f.reader.touched()
        runCurrent()
        assertEquals(emptyList(), f.sent)
        assertEquals(false, f.shown?.seen)
        advanceTimeBy(1)
        // Drawn again meanwhile, it is the same news.
        f.reader.shows("row", "s1", 100)
        f.reader.touched()
        runCurrent()
        assertEquals(listOf(call()), f.sent)
        assertEquals(true, f.shown?.seen)
        f.reader.touched()
        runCurrent()
        assertEquals(1, f.sent.size)
    }

    @Test
    fun timeAloneCutTextAndAnotherAppInFrontDontCount() = runTest {
        val f = Fleet(this)
        f.lists(row)
        f.reader.shows("row", "s1", 100)
        advanceTimeBy(60_000)
        runCurrent()
        assertEquals(emptyList(), f.sent)
        // Scrolled partly away: it starts again when it is back.
        f.reader.hides("row")
        f.reader.touched()
        f.reader.shows("row", "s1", 100)
        f.reader.touched()
        // Another app, and back: again.
        advanceTimeBy(6_000)
        f.reader.front(false)
        f.reader.touched()
        f.reader.front(true)
        f.reader.touched()
        // Newer news in the row: again.
        advanceTimeBy(6_000)
        f.reader.shows("row", "s1", 200)
        f.reader.touched()
        runCurrent()
        assertEquals(emptyList(), f.sent)
    }

    @Test
    fun itIsSentAgainWhileTheServerListsItAsNew() = runTest {
        val f = Fleet(this)
        f.lists(row)
        f.refuse = true
        f.repo.seeNews("s1", 100)
        runCurrent()
        assertEquals(1, f.sent.size)
        // Shown as seen all the while, and not sent with every list.
        f.lists(row)
        assertEquals(true, f.shown?.seen)
        assertEquals(1, f.sent.size)
        advanceTimeBy(5_000)
        f.refuse = false
        f.lists(row)
        assertEquals(listOf(call(), call()), f.sent)
        assertEquals(true, f.shown?.seen)
        f.lists(row.seen())
        advanceTimeBy(60_000)
        f.lists(row.seen())
        // Nor for another look at what the server has as seen.
        f.repo.seeNews("s1", 100)
        runCurrent()
        assertEquals(2, f.sent.size)
    }

    @Test
    fun newerNewsIsBrightAgain() = runTest {
        val f = Fleet(this)
        f.lists(row)
        f.repo.seeNews("s1", 100)
        runCurrent()
        f.lists(row.copy(news = SessionNews("Another", at = 200)))
        assertEquals(false, f.shown?.seen)
        // An older sighting never takes back a newer one.
        f.repo.seeNews("s1", 200)
        f.repo.seeNews("s1", 100)
        runCurrent()
        assertEquals(listOf(call(), call(200)), f.sent)
        assertEquals(true, f.shown?.seen)
    }

    @Test
    fun openingItsSessionSeesItAndItsScreenKeepsItUntilItCanBeRead() = runTest {
        val f = Fleet(this)
        // Opened from a push, before the server's list is here.
        f.reader.opened { "s1" }
        runCurrent()
        assertEquals(emptyList(), f.sent)
        f.lists(row)
        runCurrent()
        assertEquals(listOf(call()), f.sent)
        fun strip() = openNews(f.repo.state.value.snapshot!!.sessions.single(), f.reader.held.value)?.text
        assertEquals(NEWS, strip())
        f.reader.shows("strip", "s1", 100)
        f.reader.touched()
        assertEquals(NEWS, strip())
        advanceTimeBy(5_000)
        f.reader.touched()
        runCurrent()
        assertNull(strip())
        assertEquals(1, f.sent.size)
    }

    @Test
    fun newsThatComesWhileItsSessionIsOpenWaitsForATouch() = runTest {
        val f = Fleet(this)
        f.lists(row.copy(news = null))
        f.reader.opened { "s1" }
        runCurrent()
        f.lists(row)
        runCurrent()
        assertEquals(emptyList(), f.sent)
        assertEquals(news, openNews(row, f.reader.held.value))
        assertNull(openNews(row.seen(), f.reader.held.value))
        assertNull(openNews(row.copy(news = null), f.reader.held.value))
    }

    @Test
    fun leavingItsScreenLetsGoOfIt() = runTest {
        val f = Fleet(this)
        f.lists(row)
        f.reader.opened { "s1" }
        runCurrent()
        assertEquals(setOf("s1"), f.reader.held.value.keys)
        f.reader.left("s1")
        assertEquals(emptyMap(), f.reader.held.value)
    }

    // The banner

    @Test
    fun onlyNewsThatJustCameIsABanner() = runTest {
        val states = MutableStateFlow(SessionsState())
        val front = MutableStateFlow(true)
        val system = mutableListOf<WaitingAlert>()
        val w = WaitingNotifications(states, { true }, object : Notifier {
            override fun waiting(alert: WaitingAlert) { system += alert }
            override fun clear(sessionId: String) {}
            override fun clearAllBut(waiting: Set<String>) {}
            override fun clearFinished() {}
        }, backgroundScope, front)
        val told = mutableListOf<String>()
        backgroundScope.launch { w.news.collect { told += "${it.name}: ${it.text}" } }
        w.start()
        var n = 0L
        fun lists(vararg s: FleetSession): List<String> {
            told.clear()
            states.value = SessionsState(Snapshot(sessions = s.toList()), Link.Live, ++n)
            runCurrent()
            return told.toList()
        }
        runCurrent()
        // There before the app was.
        assertEquals(emptyList(), lists(row))
        assertEquals(emptyList(), lists(row))
        fun at(t: Long, text: String = "News $t") = row.copy(news = SessionNews(text, t))
        assertEquals(listOf("photo upload: News 200"), lists(at(200)))
        assertEquals(emptyList(), lists(at(200)))
        // Gone with its machine and back.
        assertEquals(emptyList(), lists())
        assertEquals(emptyList(), lists(at(200)))
        // Seen elsewhere already, or automated.
        assertEquals(emptyList(), lists(at(300).seen()))
        assertEquals(emptyList(), lists(at(400).copy(automated = Automated())))
        // Its session is open.
        w.viewing = "s1"
        assertEquals(emptyList(), lists(at(500)))
        w.viewing = null
        // With a question: that has the banner.
        assertEquals(emptyList(), lists(at(600).copy(state = SessionState.Blocked, needs = "Which one?")))
        // With a permission prompt, too. News told later, while it still stands there, is new.
        val cues = mutableListOf<String?>()
        backgroundScope.launch { w.inApp.collect { cues += it.body } }
        assertEquals(listOf("photo upload: News 650"), lists(at(650)))
        assertEquals(emptyList(), lists(prompted.copy(news = SessionNews("News 660", 660))))
        assertEquals(listOf<String?>("Asks for a permission: Bash"), cues)
        assertEquals(listOf("photo upload: News 670"), lists(prompted.copy(news = SessionNews("News 670", 670))))
        assertEquals(1, cues.size)
        // Away: the server's push tells it, nothing from here.
        front.value = false
        system.clear()
        assertEquals(emptyList(), lists(at(700)))
        assertEquals(emptyList(), system)
    }
}
