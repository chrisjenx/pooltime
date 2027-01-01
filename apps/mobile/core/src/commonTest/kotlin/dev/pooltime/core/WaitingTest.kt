package dev.pooltime.core

import dev.pooltime.core.notify.WaitingWatcher
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.Snapshot
import kotlinx.coroutines.launch
import kotlin.test.Test
import kotlin.test.assertEquals

class WaitingTest {
    private fun s(id: String, state: SessionState, waiting: String? = null) =
        FleetSession(machine = "mini-1", sessionId = id, name = "fix $id", state = state, waitingFor = waiting?.let { "input" }, needs = waiting)

    @Test
    fun only_new_waits_alert_and_the_first_snapshot_is_a_baseline() {
        val w = WaitingWatcher()
        // Already waiting when the stream starts: no alert.
        assertEquals(0, w.next(Snapshot(sessions = listOf(s("a", SessionState.Blocked), s("b", SessionState.Working)))).first.size)
        // b starts waiting: one alert, with its question.
        val (alerts, ended) = w.next(Snapshot(sessions = listOf(s("a", SessionState.Blocked), s("b", SessionState.Blocked, "Which database?\nmore"))))
        assertEquals(listOf("b"), alerts.map { it.sessionId })
        assertEquals("fix b", alerts[0].title)
        assertEquals("Which database?", alerts[0].body)
        assertEquals(emptyList(), ended)
        // a answered: its notification goes; a new session that arrives waiting alerts.
        val (alerts2, ended2) = w.next(Snapshot(sessions = listOf(s("a", SessionState.Working), s("b", SessionState.Blocked), s("c", SessionState.Blocked))))
        assertEquals(listOf("c"), alerts2.map { it.sessionId })
        assertEquals("Waiting for you", alerts2[0].body)
        assertEquals(listOf("a"), ended2)
        // A reconnect resets the baseline: nothing re-alerts.
        w.reset()
        assertEquals(0, w.next(Snapshot(sessions = listOf(s("b", SessionState.Blocked), s("c", SessionState.Blocked)))).first.size)
    }

    @Test
    fun a_question_on_another_sessions_board_alerts_only_once_that_lets_go_of_it() {
        val lead = dev.pooltime.core.proto.With("shop lead", "lead")
        val w = WaitingWatcher()
        fun next(s: FleetSession) = w.next(Snapshot(sessions = listOf(s))).let { (a, ended) -> a.size to ended }
        val asks = s("a", SessionState.Blocked, "Which database?")
        next(s("a", SessionState.Working))
        assertEquals(0 to emptyList(), next(asks.copy(with = lead.copy(pending = true))))
        assertEquals(0 to emptyList(), next(asks.copy(with = lead)))
        assertEquals(emptySet(), w.waiting)
        assertEquals(1 to emptyList(), next(asks))
        // Covered after its owner was told: the notification goes, and the same question is no news.
        assertEquals(0 to listOf("a"), next(asks.copy(with = lead)))
        assertEquals(0 to emptyList(), next(asks))
        assertEquals(setOf("a"), w.waiting)
        // Its next one is.
        next(asks.copy(with = lead))
        assertEquals(1 to emptyList(), next(asks.copy(needs = "Which table?")))
    }

    private val lead = dev.pooltime.core.proto.With("shop lead", "lead")
    private var now = 1_000_000L

    /** One session after another, as snapshots a second apart: the alerts' words, and whether its notification goes. */
    private inner class Follow(first: FleetSession) {
        val w = WaitingWatcher { now }

        init {
            assertEquals(emptyList(), w.next(Snapshot(sessions = listOf(first))).first)
        }

        fun snap(snap: Snapshot): List<String> {
            now += 1_000
            return w.next(snap).let { (a, ended) -> a.map { it.body } + ended.map { "ended" } }
        }

        fun next(s: FleetSession) = snap(Snapshot(sessions = listOf(s)))
    }

    private val works = s("a", SessionState.Working)

    /** With [n] questions on its board. */
    private fun FleetSession.asking(n: Int, live: Boolean = true, version: String = "v$n") =
        copy(board = dev.pooltime.core.board.BoardInfo("shop", n, version, "/home/user/board.json", live = live))

    @Test
    fun aBoardAlertsOnceWhenItsQuestionsGoFromNoneToSome() {
        val f = Follow(works.asking(0))
        assertEquals(listOf("3 questions"), f.next(works.asking(3)))
        assertEquals(setOf("a"), f.w.waiting)
        // More, fewer, and whatever the session does meanwhile.
        for (s in listOf(works.asking(5), works.asking(1), s("a", SessionState.Done).asking(1))) assertEquals(emptyList(), f.next(s))
        // Stale, the questions are still there; back, they are no news.
        assertEquals(emptyList(), f.next(works.asking(1, live = false)))
        assertEquals(setOf("a"), f.w.waiting)
        now += 30 * 60_000
        assertEquals(emptyList(), f.next(works.asking(1)))
        // Nor are others after a moment.
        f.next(works.asking(1, live = false))
        now += 4 * 60_000
        assertEquals(emptyList(), f.next(works.asking(3)))
        // After long they are: whoever keeps it was away.
        f.next(works.asking(3, live = false))
        now += 30 * 60_000
        assertEquals(emptyList(), f.next(works.asking(2, live = false)))
        assertEquals(listOf("2 questions"), f.next(works.asking(2)))
        assertEquals(listOf("ended"), f.next(works.asking(0)))
        assertEquals(emptySet(), f.w.waiting)
        assertEquals(listOf("1 question"), f.next(works.asking(1)))
        // What an automated one keeps is not its owner's.
        val auto = Follow(works.asking(0).copy(automated = dev.pooltime.core.proto.Automated()))
        assertEquals(emptyList(), auto.next(works.asking(2).copy(automated = dev.pooltime.core.proto.Automated())))
        assertEquals(emptySet(), auto.w.waiting)
        assertEquals(emptyList(), auto.next(works.asking(2)))
    }

    @Test
    fun aBoardThereAtTheStartIsKnownAlsoWhenItWasStale() {
        for (live in listOf(true, false)) {
            val f = Follow(works.asking(2, live))
            assertEquals(setOf("a"), f.w.waiting)
            assertEquals(emptyList(), f.next(works.asking(2)))
        }
        // Since when it was, nobody knows: another one is news.
        assertEquals(listOf("3 questions"), Follow(works.asking(2, live = false)).next(works.asking(3)))
        // One that is first seen later, or comes with its session, is news once it is live.
        val f = Follow(works.asking(0))
        assertEquals(emptyList(), f.next(works.asking(2, live = false)))
        assertEquals(listOf("2 questions"), f.next(works.asking(2)))
    }

    @Test
    fun aBoardThatIsGoneForAMomentIsNoNewsWhenItIsBack() {
        val f = Follow(works.asking(0))
        f.next(works.asking(1))
        assertEquals(emptyList(), f.next(works))
        assertEquals(setOf("a"), f.w.waiting)
        now += 4 * 60_000
        // With whatever questions.
        assertEquals(emptyList(), f.next(works.asking(2)))
        f.next(works)
        now += 5 * 60_000
        assertEquals(listOf("ended"), f.next(works))
        assertEquals(listOf("1 question"), f.next(works.asking(1)))
        // Its session away with it, for longer.
        f.snap(Snapshot())
        now += 50 * 60_000
        assertEquals(emptyList(), f.next(works.asking(1)))
    }

    @Test
    fun aBoardThatWasAwayForLongIsNewsOnlyWhenItIsAnother() {
        // Stale first or gone first, it is away from then on.
        for (away in listOf(listOf(works), listOf(works.asking(2, live = false)), listOf(works, works.asking(2, live = false)), listOf(works.asking(2, live = false), works))) {
            for ((back, alerts) in listOf(works.asking(2) to emptyList(), works.asking(2, version = "v9") to listOf("2 questions"))) {
                val f = Follow(works.asking(0))
                f.next(works.asking(2))
                for (s in away) {
                    f.next(s)
                    now += 3 * 60_000
                }
                now += 3 * 60_000
                f.next(away.last())
                assertEquals(alerts, f.next(back), "$away, back as ${back.board?.version}")
                assertEquals(setOf("a"), f.w.waiting)
            }
        }
    }

    @Test
    fun anAnswerToTheSessionsOwnDialogLeavesTheNotificationOfItsBoard() {
        val f = Follow(works.asking(0))
        f.next(works.asking(2))
        assertEquals(listOf("Which region?"), f.next(s("a", SessionState.Blocked, "Which region?").asking(2)))
        assertEquals(emptyList(), f.next(works.asking(2)))
        assertEquals(setOf("a"), f.w.waiting)
        // Both at once are one, in the words of its own.
        val g = Follow(works.asking(0))
        assertEquals(listOf("Which region?"), g.next(s("a", SessionState.Blocked, "Which region?").asking(2)))
        assertEquals(emptyList(), g.next(works.asking(2)))
        // The board's, where its own was known.
        val own = s("a", SessionState.Blocked, "Which region?")
        val h = Follow(own.asking(0))
        assertEquals(listOf("2 questions"), h.next(own.asking(2)))
    }

    @Test
    fun aGuessBesideTheBoardIsOfItAlsoOnceThatIsStale() {
        fun guess(live: Boolean, text: String = "Answer on the board") =
            dev.pooltime.core.sessions.byItsBoard(s("a", SessionState.Blocked, text).asking(1, live).copy(guessed = live))
        val f = Follow(works.asking(0))
        assertEquals(listOf("1 question"), f.next(guess(true)))
        assertEquals(emptyList(), f.next(guess(false)))
        assertEquals(emptyList(), f.next(guess(true)))
        assertEquals(emptyList(), f.next(guess(false)))
        // The same words after another turn are news, and so are others.
        f.next(works.asking(1, live = false))
        assertEquals(listOf("Answer on the board"), f.next(guess(false)))
        f.next(guess(true))
        assertEquals(listOf("Which zone?"), f.next(guess(false, "Which zone?")))
        // Also when the board is gone for long.
        val g = Follow(works.asking(0))
        g.next(guess(true))
        val alone = guess(false).copy(board = null)
        repeat(3) {
            assertEquals(emptyList(), g.next(alone))
            now += 6 * 60_000
        }
        assertEquals(setOf("a"), g.w.waiting)
        // An automated session's board told nobody.
        val auto = Follow(works.asking(0))
        auto.next(guess(true).copy(automated = dev.pooltime.core.proto.Automated()))
        auto.next(guess(false).copy(automated = dev.pooltime.core.proto.Automated(), with = lead))
        assertEquals(listOf("Answer on the board"), auto.next(guess(false)))
    }

    /** A limit or a sign-in stops a session, and may leave the words that were a guess until then. */
    @Test
    fun aStopWithTheWordsOfAGuessIsNewsBesideTheLiveBoard() {
        for (questions in listOf(0, 1)) {
            val stopped = s("a", SessionState.Blocked, "Shall I go on?").asking(questions)
            val guess = dev.pooltime.core.sessions.byItsBoard(stopped.copy(guessed = true))
            val f = Follow(works.asking(0))
            // Its owner was told of the words.
            f.next(stopped.asking(questions, live = false))
            f.next(guess)
            assertEquals(emptyList(), f.next(guess))
            assertEquals(listOf("Shall I go on?"), f.next(stopped))
            assertEquals(emptyList(), f.next(stopped))
            // A reply to the guess that didn't take is no stop.
            val g = Follow(works.asking(0))
            g.next(stopped.asking(questions, live = false))
            g.next(guess)
            g.next(works.asking(questions).copy(unsettled = true))
            g.next(guess)
            assertEquals(emptyList(), g.next(stopped.asking(questions, live = false)))
        }
        // Nor is a question of its own that was on another session's board meanwhile.
        val asks = which.asking(1)
        val f = Follow(works.asking(1))
        assertEquals(listOf("Which database?"), f.next(asks))
        f.next(asks.copy(with = lead))
        assertEquals(emptyList(), f.next(asks))
    }

    /** Beside a board with nothing on it nobody was told of the guess, until it counts. */
    @Test
    fun aGuessBesideAnEmptyBoardAlertsOnceForEachTurn() {
        fun guess(live: Boolean) =
            dev.pooltime.core.sessions.byItsBoard(s("a", SessionState.Blocked, "Shall I go on?").asking(0, live).copy(guessed = live))
        val f = Follow(works.asking(0))
        repeat(2) {
            f.next(works.asking(0))
            assertEquals(emptyList(), f.next(guess(true)))
            assertEquals(listOf("Shall I go on?"), f.next(guess(false)))
            repeat(3) {
                assertEquals(listOf("ended"), f.next(guess(true)))
                assertEquals(emptyList(), f.next(guess(false)))
            }
        }
    }

    private fun flag(what: String = "Plug in your iPhone", source: dev.pooltime.core.proto.FlagSource = dev.pooltime.core.proto.FlagSource.Agent) =
        dev.pooltime.core.proto.NeedsYou(what, source = source, since = 5)

    private val plug = "Needs you: Plug in your iPhone"

    @Test
    fun aFlagAndABoardAreOneAlertOnlyShortlyAfterEachOther() {
        val up = works.copy(needsYou = flag())
        Follow(works.asking(0)).let { f ->
            assertEquals(listOf(plug), f.next(up.asking(1)))
            assertEquals(emptyList(), f.next(up.asking(2)))
        }
        for ((minutes, one) in listOf(1 to true, 3 to false)) {
            val board = Follow(works.asking(0))
            assertEquals(listOf("1 question"), board.next(works.asking(1)))
            now += minutes * 60_000
            assertEquals(if (one) emptyList() else listOf(plug), board.next(up.asking(1)))
            // Settled while the board waits, it leaves the notification.
            assertEquals(emptyList(), board.next(works.asking(1)))
            assertEquals(setOf("a"), board.w.waiting)
            val first = Follow(works.asking(0))
            assertEquals(listOf(plug), first.next(up.asking(0)))
            now += minutes * 60_000
            assertEquals(if (one) emptyList() else listOf("1 question"), first.next(up.asking(1)))
        }
        // One flag shares the alert: the next one, right after it, is news.
        val other = works.copy(needsYou = flag("Unlock it"))
        Follow(works.asking(0)).let { f ->
            f.next(works.asking(1))
            assertEquals(emptyList(), f.next(up.asking(1)))
            assertEquals(listOf("Needs you: Unlock it"), f.next(other.asking(1)))
        }
        Follow(works.asking(0)).let { f ->
            f.next(up.asking(0))
            assertEquals(emptyList(), f.next(up.asking(1)))
            assertEquals(listOf("Needs you: Unlock it"), f.next(other.asking(1)))
        }
        // Also of a board that is news as it was away for long.
        Follow(works.asking(0)).let { f ->
            f.next(works.asking(1))
            f.next(works)
            now += 6 * 60_000
            assertEquals(listOf("2 questions"), f.next(works.asking(2)))
            assertEquals(emptyList(), f.next(up.asking(2)))
        }
        // A waiting script's is no word of its agent's.
        Follow(works.asking(0)).let { f ->
            f.next(works.asking(1))
            assertEquals(listOf(plug), f.next(works.copy(needsYou = flag(source = dev.pooltime.core.proto.FlagSource.Shell)).asking(1)))
        }
        // Nor does one say anything of a board or a flag that was there at the start.
        assertEquals(listOf(plug), Follow(works.asking(1)).next(up.asking(1)))
        assertEquals(listOf("1 question"), Follow(up.asking(0)).next(up.asking(1)))
    }

    private val which = s("a", SessionState.Blocked, "Which database?")

    /** Told of [which], which another session then has on its board. */
    private fun covered(was: FleetSession = which): Follow = Follow(works).also {
        assertEquals(1, it.next(was).size)
        assertEquals(listOf("ended"), it.next(was.copy(with = lead)))
    }

    @Test
    fun aQuestionIsKnownByItsDialogWhereThatIsGiven() {
        fun after(was: FleetSession, now: FleetSession) = covered(was).next(now).size
        val hooked = which.copy(dialogHook = "t1")
        // The hook beside it came or went meanwhile.
        assertEquals(0, after(hooked, which))
        assertEquals(0, after(which, hooked))
        assertEquals(0, after(hooked, which.copy(dialog = "t1")))
        // The same dialog in other words, and another in the same.
        assertEquals(0, after(hooked, hooked.copy(needs = "answer: Which database? (A / B)")))
        assertEquals(1, after(hooked, which.copy(dialog = "t2")))
        // Which one it shows nobody knows: the words say.
        for (unsure in listOf(which.copy(dialog = "t1", dialogHook = "t2"), which.copy(dialog = "t2", dialogs = true))) {
            assertEquals(0, after(hooked, unsure))
            assertEquals(1, after(hooked, unsure.copy(needs = "Which table?")))
        }
        // Nothing is known of what it asks.
        assertEquals(0, after(which.copy(needs = null), which.copy(needs = null)))
        assertEquals(1, after(which.copy(needs = null), which))
    }

    @Test
    fun aQuestionItsOwnerWasToldOfIsNoNewsAfterItsSessionWasAway() {
        val away = listOf(
            "missing" to Snapshot(),
            "offline" to Snapshot(offlineSessions = listOf(which.copy(offlineSince = 1))),
        )
        for ((how, gone) in away) {
            for (told in listOf({ covered() }, { Follow(works).also { it.next(which) } })) {
                val f = told()
                f.snap(gone)
                assertEquals(emptySet(), f.w.waiting, how)
                now += 50 * 60_000
                f.snap(gone)
                assertEquals(emptyList(), f.next(which), how)
                // Another one that came up meanwhile is.
                f.snap(gone)
                assertEquals(listOf("Which table?"), f.next(which.copy(needs = "Which table?")), how)
                repeat(2) {
                    f.snap(gone)
                    now += 35 * 60_000
                }
                f.snap(gone)
                assertEquals(1, f.next(which.copy(needs = "Which table?")).size, "$how: forgotten after an hour")
            }
        }
    }

    @Test
    fun aQuestionWhoseReplyDidNotTakeIsNoNews() {
        val replied = works.copy(unsettled = true)
        for (back in listOf(which, which.copy(with = lead))) {
            val f = covered()
            f.next(replied)
            assertEquals(emptyList(), f.next(back))
            assertEquals(emptyList(), f.next(which))
        }
        // It was read: asked again, it is.
        val f = covered()
        f.next(replied)
        f.next(works)
        assertEquals(1, f.next(which).size)
    }

    @Test
    fun aQuestionToldToNobodyIsNewsOnceItIsItsOwners() {
        // While its session was automated.
        val auto = which.copy(automated = dev.pooltime.core.proto.Automated())
        val f = Follow(works)
        f.next(auto)
        f.next(auto.copy(with = lead))
        assertEquals(1, f.next(which).size)
        // Covered from the start.
        assertEquals(1, Follow(which.copy(with = lead)).next(which).size)
    }

    @Test
    fun aFlagIsNoNewsAfterItsSessionWasMissing() {
        val up = works.copy(needsYou = flag())
        val f = Follow(works)
        f.next(up)
        assertEquals(listOf("ended"), f.snap(Snapshot()))
        assertEquals(emptyList(), f.next(up))
    }
}

class WaitingAutomatedTest {
    private fun s(state: SessionState, automated: Boolean) = Snapshot(
        sessions = listOf(
            FleetSession(
                machine = "mini-1",
                sessionId = "a",
                name = "worker",
                state = state,
                automated = if (automated) dev.pooltime.core.proto.Automated() else null,
            ),
        ),
    )

    @Test
    fun an_automated_session_never_alerts_and_tagging_one_clears_its_alert() {
        val w = WaitingWatcher()
        w.next(s(SessionState.Working, true))
        assertEquals(0, w.next(s(SessionState.Blocked, true)).first.size)
        // Untagged while it waits: no news.
        assertEquals(0, w.next(s(SessionState.Blocked, false)).first.size)
        w.next(s(SessionState.Working, false))
        assertEquals(1, w.next(s(SessionState.Blocked, false)).first.size)
        assertEquals(listOf("a"), w.next(s(SessionState.Blocked, true)).second)
    }
}

class WaitingGroupTest {
    private fun s(id: String, label: String?) =
        FleetSession(machine = "mini-1", sessionId = id, name = "fix $id", state = SessionState.Blocked, profileLabel = label)

    @Test
    fun alerts_group_by_profile_only_when_the_fleet_spans_two() {
        val one = Snapshot(sessions = listOf(s("a", "Work"), s("b", "Work")))
        val a = dev.pooltime.core.notify.alertOf(one.sessions[0], one)
        assertEquals("pooltime", a.group)
        assertEquals(null, a.profile)
        val two = Snapshot(sessions = listOf(s("a", "Work"), s("b", "Home"), s("c", null)))
        val b = dev.pooltime.core.notify.alertOf(two.sessions[1], two)
        assertEquals("Home", b.group)
        assertEquals("Home", b.profile)
        assertEquals("pooltime", dev.pooltime.core.notify.alertOf(two.sessions[2], two).group)
    }
}

class SessionLinkTest {
    @Test
    fun session_links_parse() {
        assertEquals("abc-123", dev.pooltime.core.DeepLinks.parseSession("pooltime://session/abc-123"))
        assertEquals("4a601908-d564-4849-b34e-be53ef03c1f4", dev.pooltime.core.DeepLinks.parseSession("pooltime://session/4a601908-d564-4849-b34e-be53ef03c1f4?x=1"))
        assertEquals(null, dev.pooltime.core.DeepLinks.parseSession("pooltime://session/.."))
        assertEquals(null, dev.pooltime.core.DeepLinks.parseSession("pooltime://session/."))
        assertEquals(null, dev.pooltime.core.DeepLinks.parseSession("pooltime://session/a%2F..%2Fb"))
        assertEquals(null, dev.pooltime.core.DeepLinks.parseSession("pooltime://session/a/b"))
        assertEquals(null, dev.pooltime.core.DeepLinks.parseSession("pooltime://session/-x"))
        assertEquals(null, dev.pooltime.core.DeepLinks.parseSession("pooltime://session/"))
        assertEquals(null, dev.pooltime.core.DeepLinks.parseSession("pooltime://join/ptj1.x"))
    }
}

class WaitingNotificationsTest {
    private fun s(id: String, state: SessionState) = FleetSession(machine = "mini-1", sessionId = id, name = "fix $id", state = state)
    private fun live(vararg s: FleetSession) = dev.pooltime.core.repo.SessionsState(snapshot = Snapshot(sessions = s.toList(), serverCapabilities = listOf(dev.pooltime.core.proto.ServerCapability.APP_PRESENCE)))

    private class Recorder : dev.pooltime.core.notify.Notifier {
        val posted = mutableListOf<String>()
        val cleared = mutableListOf<String>()
        val kept = mutableListOf<Set<String>>()
        override fun waiting(alert: dev.pooltime.core.notify.WaitingAlert) {
            posted += alert.sessionId
        }
        override fun clear(sessionId: String) {
            cleared += sessionId
        }
        override fun clearAllBut(waiting: Set<String>) {
            kept += waiting
        }
        var finishedCleared = 0
        override fun clearFinished() {
            finishedCleared++
        }
    }

    private fun kotlinx.coroutines.test.TestScope.setup(foreground: Boolean, on: Boolean = true, registered: Boolean = true): Triple<kotlinx.coroutines.flow.MutableStateFlow<dev.pooltime.core.repo.SessionsState>, kotlinx.coroutines.flow.MutableStateFlow<Boolean>, Pair<Recorder, dev.pooltime.core.notify.WaitingNotifications>> {
        val states = kotlinx.coroutines.flow.MutableStateFlow(dev.pooltime.core.repo.SessionsState())
        val fg = kotlinx.coroutines.flow.MutableStateFlow(foreground)
        val rec = Recorder()
        val w = dev.pooltime.core.notify.WaitingNotifications(states, { on }, rec, backgroundScope, fg) { registered }
        w.start()
        return Triple(states, fg, rec to w)
    }

    @Test
    fun in_the_background_a_new_wait_is_a_notification() = kotlinx.coroutines.test.runTest {
        val (states, _, rw) = setup(foreground = false)
        val (rec, w) = rw
        val cues = mutableListOf<String>()
        backgroundScope.launch(kotlinx.coroutines.test.UnconfinedTestDispatcher(testScheduler)) { w.inApp.collect { cues += it.sessionId } }
        states.value = live(s("a", SessionState.Working))
        testScheduler.runCurrent()
        states.value = live(s("a", SessionState.Blocked))
        testScheduler.runCurrent()
        assertEquals(listOf("a"), rec.posted)
        assertEquals(emptyList(), cues)
    }

    @Test
    fun in_the_foreground_no_notification_only_a_cue_and_none_for_the_open_session() = kotlinx.coroutines.test.runTest {
        val (states, _, rw) = setup(foreground = true)
        val (rec, w) = rw
        val cues = mutableListOf<String>()
        backgroundScope.launch(kotlinx.coroutines.test.UnconfinedTestDispatcher(testScheduler)) { w.inApp.collect { cues += it.sessionId } }
        states.value = live(s("a", SessionState.Working), s("b", SessionState.Working))
        testScheduler.runCurrent()
        w.viewing = "b"
        states.value = live(s("a", SessionState.Blocked), s("b", SessionState.Blocked))
        testScheduler.runCurrent()
        assertEquals(emptyList(), rec.posted)
        assertEquals(listOf("a"), cues)
    }

    @Test
    fun what_one_waits_for_is_said_in_plain_words() {
        fun says(needs: String?, s: (FleetSession) -> FleetSession = { it }) = dev.pooltime.core.notify.waitsFor(s(s("a", SessionState.Blocked).copy(needs = needs)))
        assertEquals("Wants to run a command", says("approve Bash: git push origin main"))
        assertEquals("Wants to use mcp__shop__buy", says("approve mcp__shop__buy"))
        assertEquals("Asks for your permission", says(null) { it.copy(waitingFor = "permission") })
        assertEquals("Has a plan for you to approve", says("approve ExitPlanMode"))
        assertEquals("Which colour? (Red · Blue)", says("answer: Which colour? (Red · Blue)"))
        assertEquals("Plug in the test phone", says(null) { it.copy(state = SessionState.Working, needsYou = dev.pooltime.core.proto.NeedsYou(what = "Plug in the test phone")) })
        // What it stands at goes before its flag, and that before what it only wrote.
        val flagged = { f: FleetSession -> f.copy(needsYou = dev.pooltime.core.proto.NeedsYou(what = "Plug in the test phone")) }
        assertEquals("Wants to run a command (and 1 more)", says("approve Bash: ls") { flagged(it).copy(promptHooks = listOf("p1", "p2")) })
        assertEquals("Which colour?", says("answer: Which colour?", flagged))
        assertEquals("Plug in the test phone", says("Shall I go on?", flagged))
        assertEquals("2 questions", says(null) { it.copy(state = SessionState.Working, board = dev.pooltime.core.board.BoardInfo("shop", 2, "v2", "/home/user/board.json", live = true)) })
        assertEquals("Waits for your answer", says(null))
    }

    /** What one waits for that an assistant looks after, the server's push for the assistant tells of: no notification, no banner, and that one stays. */
    @Test
    fun what_an_assistant_looks_after_alerts_nobody_here() = kotlinx.coroutines.test.runTest {
        fun of(s: FleetSession, waits: Boolean) = s.copy(alertsWith = dev.pooltime.core.proto.AlertsWith("shop", "lead", waits))
        for (foreground in listOf(false, true)) {
            val (states, _, rw) = setup(foreground)
            val (rec, w) = rw
            val cues = mutableListOf<String>()
            backgroundScope.launch(kotlinx.coroutines.test.UnconfinedTestDispatcher(testScheduler)) { w.inApp.collect { cues += it.sessionId } }
            fun next(vararg s: FleetSession) {
                states.value = live(*s)
                testScheduler.runCurrent()
            }
            val rests = of(s("lead", SessionState.Done), false)
            next(rests, of(s("a", SessionState.Working), false), s("b", SessionState.Working))
            next(rests, of(s("a", SessionState.Blocked), true), s("b", SessionState.Blocked))
            assertEquals(listOf("b"), rec.posted + cues)
            // "b" told of its question itself; then the assistant takes it on.
            next(rests, of(s("a", SessionState.Blocked), true), of(s("b", SessionState.Blocked), true))
            assertEquals(emptyList(), rec.cleared)
            next(rests, of(s("a", SessionState.Working), false), of(s("b", SessionState.Working), false))
            assertEquals(listOf("b"), rec.posted + cues)
        }
    }

    /** Where no push comes, the app tells of it as of any other session. */
    @Test
    fun without_a_push_the_app_alerts_of_it_itself() = kotlinx.coroutines.test.runTest {
        fun a(state: SessionState) = s("a", state).copy(alertsWith = dev.pooltime.core.proto.AlertsWith("shop", "lead", state == SessionState.Blocked))
        for ((registered, able) in listOf(false to true, true to false, true to true)) {
            val (states, _, rw) = setup(foreground = false, registered = registered)
            for (state in listOf(SessionState.Working, SessionState.Blocked)) {
                states.value = live(a(state)).let { if (able) it else it.copy(snapshot = it.snapshot!!.copy(serverCapabilities = emptyList())) }
                testScheduler.runCurrent()
            }
            assertEquals(if (registered && able) emptyList() else listOf("a"), rw.first.posted, "$registered $able")
        }
    }

    /** The sweep on return leaves the assistant's notification while anything it tells of is open. */
    @Test
    fun the_assistants_notification_stays_while_it_has_a_question() = kotlinx.coroutines.test.runTest {
        fun lead(waits: Boolean) = s("lead", SessionState.Done).copy(alertsWith = dev.pooltime.core.proto.AlertsWith("shop", "lead", waits))
        val (states, fg, rw) = setup(foreground = false)
        for ((waits, kept) in listOf(true to setOf("lead"), false to emptySet())) {
            fg.value = false
            testScheduler.runCurrent()
            fg.value = true
            testScheduler.runCurrent()
            states.value = live(lead(waits))
            testScheduler.runCurrent()
            assertEquals(kept, rw.first.kept.last())
        }
    }

    @Test
    fun coming_to_the_foreground_clears_what_no_longer_waits() = kotlinx.coroutines.test.runTest {
        val (states, fg, rw) = setup(foreground = false)
        val (rec, _) = rw
        states.value = live(s("a", SessionState.Working))
        testScheduler.runCurrent()
        assertEquals(emptyList(), rec.kept)
        // Back on screen: the stream's first fresh snapshot says which still wait.
        fg.value = true
        testScheduler.runCurrent()
        states.value = live(s("a", SessionState.Done), s("b", SessionState.Blocked))
        testScheduler.runCurrent()
        assertEquals(listOf(setOf("b")), rec.kept)
        // Away and back with nothing changed: the stream's same snapshot still sweeps.
        fg.value = false
        testScheduler.runCurrent()
        fg.value = true
        testScheduler.runCurrent()
        states.value = states.value.copy(updatedAt = 2)
        testScheduler.runCurrent()
        assertEquals(listOf(setOf("b"), setOf("b")), rec.kept)
        // Once per return to the foreground.
        states.value = live(s("a", SessionState.Working), s("b", SessionState.Blocked))
        testScheduler.runCurrent()
        assertEquals(2, rec.kept.size)
        // A cached copy says nothing about what waits now.
        fg.value = false
        testScheduler.runCurrent()
        fg.value = true
        testScheduler.runCurrent()
        states.value = live(s("c", SessionState.Blocked)).copy(cached = true)
        testScheduler.runCurrent()
        assertEquals(2, rec.kept.size)
    }

    /** Back after a while: the list from before sweeps nothing while it connects, and what the new one brings has no banner. */
    @Test
    fun only_the_new_list_sweeps_and_it_cues_nothing() = kotlinx.coroutines.test.runTest {
        val (states, fg, rw) = setup(foreground = true)
        val (rec, w) = rw
        val cues = mutableListOf<String>()
        backgroundScope.launch(kotlinx.coroutines.test.UnconfinedTestDispatcher(testScheduler)) { w.inApp.collect { cues += it.sessionId } }
        fun next(state: dev.pooltime.core.repo.SessionsState) {
            states.value = state
            testScheduler.runCurrent()
        }
        val before = live(s("a", SessionState.Working), s("b", SessionState.Working)).copy(updatedAt = 1)
        next(before)
        rec.kept.clear()
        for (front in listOf(false, true)) {
            fg.value = front
            testScheduler.runCurrent()
        }
        next(before.copy(link = dev.pooltime.core.repo.Link.Connecting))
        assertEquals(emptyList(), rec.kept)
        next(live(s("a", SessionState.Blocked), s("b", SessionState.Working)).copy(updatedAt = 2))
        assertEquals(listOf(setOf("a")), rec.kept)
        assertEquals(emptyList(), cues)
        next(live(s("a", SessionState.Blocked), s("b", SessionState.Blocked)).copy(updatedAt = 3))
        assertEquals(listOf("b"), cues)
    }

    /** The first list can overtake the word that the app is on screen: what the next one brings has its banner. */
    @OptIn(kotlinx.coroutines.ExperimentalForInheritanceCoroutinesApi::class)
    @Test
    fun a_list_before_the_word_of_the_foreground_takes_no_cue_along() = kotlinx.coroutines.test.runTest {
        val fg = kotlinx.coroutines.flow.MutableStateFlow(true)
        val late = object : kotlinx.coroutines.flow.StateFlow<Boolean> by fg {
            override suspend fun collect(collector: kotlinx.coroutines.flow.FlowCollector<Boolean>): Nothing {
                kotlinx.coroutines.delay(100)
                fg.collect(collector)
            }
        }
        val states = kotlinx.coroutines.flow.MutableStateFlow(live(s("a", SessionState.Working)).copy(updatedAt = 1))
        val rec = Recorder()
        val w = dev.pooltime.core.notify.WaitingNotifications(states, { true }, rec, backgroundScope, late) { true }
        val cues = mutableListOf<String>()
        backgroundScope.launch(kotlinx.coroutines.test.UnconfinedTestDispatcher(testScheduler)) { w.inApp.collect { cues += it.sessionId } }
        w.start()
        testScheduler.runCurrent()
        assertEquals(1, rec.kept.size)
        testScheduler.advanceTimeBy(200)
        states.value = live(s("a", SessionState.Blocked)).copy(updatedAt = 2)
        testScheduler.runCurrent()
        assertEquals(listOf("a"), cues)
        assertEquals(1, rec.kept.size)
    }

    @Test
    fun a_long_question_is_cut_between_letters() {
        val needs = "x".repeat(98) + "\uD83D\uDE00 and more"
        assertEquals("x".repeat(98) + "…", dev.pooltime.core.notify.alertOf(s("a", SessionState.Blocked).copy(needs = needs)).body)
    }

    @Test
    fun a_flag_keeps_its_notification_and_its_cue_says_what() = kotlinx.coroutines.test.runTest {
        val (states, _, rw) = setup(foreground = true)
        val (rec, w) = rw
        val cues = mutableListOf<String>()
        backgroundScope.launch(kotlinx.coroutines.test.UnconfinedTestDispatcher(testScheduler)) { w.inApp.collect { cues += it.cue } }
        val flag = dev.pooltime.core.proto.NeedsYou("Plug in your iPhone", since = 5)
        states.value = live(s("a", SessionState.Working).copy(needsYou = flag), s("b", SessionState.Working), s("c", SessionState.Working))
        testScheduler.runCurrent()
        // Coming to the app clears the notifications of the others only.
        assertEquals(listOf(setOf("a")), rec.kept)
        states.value = live(s("a", SessionState.Working), s("b", SessionState.Working).copy(needsYou = flag), s("c", SessionState.Blocked))
        testScheduler.runCurrent()
        assertEquals(listOf("a"), rec.cleared)
        assertEquals(listOf("fix b needs you: Plug in your iPhone", "fix c needs you"), cues)
        assertEquals(emptyList(), rec.posted)
    }

    @Test
    fun no_local_notification_while_owner_active() = kotlinx.coroutines.test.runTest {
        val (states, _, rw) = setup(foreground = false)
        val (rec, _) = rw
        states.value = live(s("a", SessionState.Working), s("b", SessionState.Working))
        testScheduler.runCurrent()
        // The owner is at a view: a new wait posts nothing (the server holds its push too).
        states.value = dev.pooltime.core.repo.SessionsState(snapshot = Snapshot(sessions = listOf(s("a", SessionState.Blocked), s("b", SessionState.Working)), ownerActive = true))
        testScheduler.runCurrent()
        assertEquals(emptyList(), rec.posted)
        // Away again: the next new wait posts as before.
        states.value = live(s("a", SessionState.Blocked), s("b", SessionState.Blocked))
        testScheduler.runCurrent()
        assertEquals(listOf("b"), rec.posted)
    }

    @Test
    fun a_clear_push_clears_the_session_or_every_finished() {
        val rec = Recorder()
        assertEquals(true, dev.pooltime.core.notify.applyClear(rec, mapOf("event" to "clear", "session" to "a")))
        assertEquals(true, dev.pooltime.core.notify.applyClear(rec, mapOf("event" to "clear", "scope" to "finished")))
        assertEquals(false, dev.pooltime.core.notify.applyClear(rec, mapOf("event" to "needs_input", "session" to "b")))
        assertEquals(listOf("a"), rec.cleared)
        assertEquals(1, rec.finishedCleared)
    }

    @Test
    fun notifications_off_means_neither() = kotlinx.coroutines.test.runTest {
        val (states, fg, rw) = setup(foreground = false, on = false)
        val (rec, w) = rw
        val cues = mutableListOf<String>()
        backgroundScope.launch(kotlinx.coroutines.test.UnconfinedTestDispatcher(testScheduler)) { w.inApp.collect { cues += it.sessionId } }
        states.value = live(s("a", SessionState.Working))
        testScheduler.runCurrent()
        states.value = live(s("a", SessionState.Blocked))
        testScheduler.runCurrent()
        fg.value = true
        states.value = live(s("a", SessionState.Working), s("b", SessionState.Blocked))
        testScheduler.runCurrent()
        assertEquals(emptyList(), rec.posted)
        assertEquals(emptyList(), cues)
    }
}
