package dev.pooltime.core

import dev.pooltime.core.board.BoardInfo
import dev.pooltime.core.proto.Activity
import dev.pooltime.core.proto.ActivityKind
import dev.pooltime.core.proto.Automated
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.NeedsYou
import dev.pooltime.core.proto.PrInfo
import dev.pooltime.core.proto.Repo
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.proto.With
import dev.pooltime.core.sessions.Counts
import dev.pooltime.core.sessions.Filter
import dev.pooltime.core.sessions.Group
import dev.pooltime.core.sessions.NewSessionRequest
import dev.pooltime.core.sessions.PrTone
import dev.pooltime.core.sessions.Section
import dev.pooltime.core.sessions.Targets
import dev.pooltime.core.sessions.ViewMode
import dev.pooltime.core.sessions.activityLabel
import dev.pooltime.core.sessions.age
import dev.pooltime.core.sessions.asks
import dev.pooltime.core.sessions.byItsBoard
import dev.pooltime.core.sessions.counts
import dev.pooltime.core.sessions.exited
import dev.pooltime.core.sessions.flagLine
import dev.pooltime.core.sessions.inside
import dev.pooltime.core.sessions.needsInput
import dev.pooltime.core.sessions.pickRepo
import dev.pooltime.core.sessions.prTone
import dev.pooltime.core.sessions.pulses
import dev.pooltime.core.sessions.repoChoices
import dev.pooltime.core.sessions.rowAge
import dev.pooltime.core.sessions.runningTurn
import dev.pooltime.core.sessions.sections
import dev.pooltime.core.sessions.stateGroup
import dev.pooltime.core.sessions.stateLabel
import dev.pooltime.core.sessions.stillWorking
import dev.pooltime.core.sessions.summary
import dev.pooltime.core.sessions.summaryIn
import dev.pooltime.core.sessions.summarySpoken
import dev.pooltime.core.sessions.homeOf
import dev.pooltime.core.sessions.tilde
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Ported from the tests of `src/fleet/view/model.rs`. */
class SessionListTest {
    private fun sess(name: String, state: SessionState, started: Long) =
        FleetSession(machine = "m", sessionId = name, name = name, state = state, startedAt = started)

    private fun snap(vararg s: FleetSession) = Snapshot(sessions = s.toList())

    private fun names(secs: List<Section>) = secs.flatMap { listOf("# ${it.title}") + it.sessions.map { s -> s.name } }

    private fun auto(name: String, state: SessionState) = sess(name, state, 1).copy(automated = Automated())

    private val lead = With("shop lead", "lead")

    @Test
    fun aQuestionOnAnotherSessionsBoardIsAskedThere() {
        val s = sess("setup", SessionState.Blocked, 1).copy(needs = "Which bundle id?", status = SessionStatus.Waiting)
        assertEquals(Group.NeedsInput, stateGroup(s))
        val covered = s.copy(with = lead)
        assertEquals(Group.Idle, stateGroup(covered))
        assertEquals("Idle", stateLabel(covered))
        assertEquals("→ shop lead · Which bundle id?", summary(covered))
        assertEquals("shop lead first · Which bundle id?", summary(covered.copy(with = lead.copy(pending = true))))
        assertEquals("→ another session · Which bundle id?", summary(covered.copy(with = With())))
        assertEquals(Counts(blocked = 1, idle = 1), counts(snap(sess("mine", SessionState.Blocked, 1), covered)))
        assertEquals(listOf("# Needs input", "mine", "# Idle", "setup"), names(sections(snap(covered, sess("mine", SessionState.Blocked, 1)))))
        // A dialog's line is its question there; where the owner answers it, it stays as it is.
        val dialog = covered.copy(needs = "answer: Which layout? (A / B)")
        assertEquals("→ shop lead · Which layout? (A / B)", summary(dialog))
        assertEquals("answer: Which layout? (A / B)", summary(dialog.copy(with = null)))
        // Nothing is known of what it asks.
        assertEquals("→ shop lead · Reading", summary(covered.copy(needs = null, detail = "Reading")))
        // It still asks: nothing runs, and a reply is its answer.
        assertTrue(asks(covered) && !needsInput(covered) && !pulses(covered) && !runningTurn(covered))
        val working = covered.copy(state = SessionState.Working, activity = Activity(ActivityKind.Active))
        assertEquals(Group.Idle, stateGroup(working))
        assertTrue(!pulses(working) && !runningTurn(working))
        // A flag that is not on that list is its owner's all the same.
        val flagged = covered.copy(needsYou = NeedsYou(what = "Plug in the phone", since = 1))
        assertEquals(Group.NeedsInput, stateGroup(flagged))
        assertTrue(!stillWorking(flagged))
        // One whose flag alone is there stays where its work puts it.
        val busy = sess("tiles", SessionState.Working, 1).copy(detail = "Reading", with = lead)
        assertEquals(Group.Working, stateGroup(busy))
        assertEquals("→ shop lead · Reading", summary(busy))
        // Its words where a flag takes the line, too.
        val line = flagLine(flagged, underNeedsInput = true)!!
        assertEquals("Plug in the phone · → shop lead · Which bundle id?", line.text + line.tail)
        assertEquals("Plug in the phone · asked by shop lead · Which bundle id?", line.spoken)
        assertEquals(null, flagLine(flagged.copy(with = null), underNeedsInput = true)!!.spoken)
        // Whatever became of its process, nothing says that it ended.
        assertTrue(!exited(covered.copy(status = null)) && exited(sess("old", SessionState.Done, 1)))
    }

    @Test
    fun aLongNameIsCutBeforeTheQuestion() {
        val s = sess("setup", SessionState.Blocked, 1).copy(needs = "Which bundle id?", with = lead.copy(name = "shop lead that looks after every page"))
        fun at(width: Int) = summaryIn(s) { it.length <= width }
        assertEquals(summary(s), at(100))
        assertEquals("→ shop lead that looks after… · Which bundle id?", at(48))
        // The room for the name has an end.
        assertEquals("→ shop lead that looks af… · Which bundle id?", at(5))
        assertEquals("shop lead that looks af… first · Which bundle id?", summaryIn(s.copy(with = s.with!!.copy(pending = true))) { false })
        assertEquals("→ shop lead · Which bundle id?", summaryIn(s.copy(with = lead)) { false })
        assertEquals("Plug in · → shop lead that looks af… · Which bundle id?", flagLine(s.copy(needsYou = NeedsYou(what = "Plug in", since = 1)), true)!!.text)
        assertEquals("asked by shop lead that looks after every page · Which bundle id?", summarySpoken(s))
        assertEquals(null, summarySpoken(s.copy(with = null)))
    }

    @Test
    fun aSessionWithQuestionsOnItsBoardNeedsYouOnce() {
        val board = BoardInfo("shop", 7, "v1", "/home/user/board.json", live = true)
        val s = sess("lead", SessionState.Working, 1).copy(board = board, activity = Activity(ActivityKind.Active))
        assertEquals(Group.NeedsInput, stateGroup(s))
        assertEquals(Counts(blocked = 1), counts(snap(s)))
        // It goes on meanwhile, and says so on its own screen.
        assertEquals("Working", stateLabel(s))
        assertTrue(pulses(s))
        assertEquals("7 questions · Reading", summary(s.copy(detail = "Reading")))
        assertEquals("1 question · Reading", summary(s.copy(detail = "Reading", board = board.copy(waiting = 1))))
        // Nobody keeps it any more, or nothing is open on it.
        assertEquals(Group.Working, stateGroup(s.copy(board = board.copy(live = false))))
        assertEquals(Group.Working, stateGroup(s.copy(board = board.copy(waiting = 0))))
    }

    @Test
    fun aGuessedWaitBesideALiveBoardGoesByWhatTheSessionDoes() {
        val board = BoardInfo("shop", 0, "v1", "/home/user/board.json", live = true)
        val s = sess("lead", SessionState.Blocked, 1).copy(needs = "Tell me when the cart may go out", detail = "Looking after the shop", status = SessionStatus.Idle, board = board, guessed = true)
        val read = byItsBoard(s)
        assertEquals(Group.Idle, stateGroup(read))
        assertEquals("Idle", stateLabel(read))
        assertEquals("idle · Looking after the shop", summary(read))
        assertTrue(!asks(read) && !pulses(read))
        assertEquals("Tell me when the cart may go out", read.guess)
        // Its process ended, or it does what this app doesn't know: idle all the same.
        assertTrue(!exited(byItsBoard(s.copy(status = null))))
        assertEquals(Group.Idle, stateGroup(byItsBoard(s.copy(activity = Activity(ActivityKind.Unknown)))))
        // What it does decides, where that is known.
        val busy = byItsBoard(s.copy(activity = Activity(ActivityKind.Background, "waiting on 2 subagents")))
        assertEquals(Group.Working to "Working", stateGroup(busy) to stateLabel(busy))
        assertEquals("waiting on 2 subagents · Looking after the shop", summary(busy))
        assertTrue(pulses(busy))
        assertEquals(Group.Scheduled, stateGroup(byItsBoard(s.copy(activity = Activity(ActivityKind.Scheduled)))))
        // Its owner is needed for what is on the board, or for a flag.
        assertEquals(Group.NeedsInput, stateGroup(byItsBoard(s.copy(board = board.copy(waiting = 2)))))
        assertEquals(Group.NeedsInput, stateGroup(byItsBoard(s.copy(needsYou = NeedsYou(what = "Plug in the phone", since = 1)))))
        // Not a guess (a dialog, a prompt, no live board), or an older server: as it was.
        val asks = s.copy(guessed = false)
        assertEquals(asks, byItsBoard(asks))
        assertEquals(Group.NeedsInput, stateGroup(asks))
    }

    @Test
    fun aTaggedSessionWaitingForInputListsUnderAutomated() {
        val s = snap(
            auto("asks", SessionState.Blocked),
            sess("mine", SessionState.Blocked, 1),
            auto("pinned", SessionState.Working).copy(pinned = true),
        ).copy(offlineSessions = listOf(auto("off", SessionState.Working).copy(offlineSince = 1)))
        assertEquals(
            listOf("# Pinned", "pinned", "# Needs input", "mine", "# Automated", "asks", "# Offline", "off"),
            names(sections(s)),
        )
    }

    @Test
    fun automatedIsOneGroupInTheFolderViewToo() {
        val s = snap(
            auto("worker", SessionState.Working).copy(projectDir = "/z/app"),
            auto("other", SessionState.Done).copy(projectDir = "/a/lib"),
            sess("mine", SessionState.Working, 1).copy(projectDir = "/z/app"),
        )
        val got = names(sections(s, mode = ViewMode.Folder))
        assertEquals(listOf("# /z/app", "mine", "# Automated"), got.take(3))
        assertEquals(5, got.size)
    }

    @Test
    fun countsLeaveAutomatedOut() {
        val c = counts(snap(auto("a", SessionState.Blocked), auto("b", SessionState.Done), sess("mine", SessionState.Working, 1)))
        assertEquals(Counts(working = 1, automated = 2), c)
    }

    @Test
    fun theAutomatedHeaderSaysWhatIsInside() {
        val rows = listOf(
            auto("a", SessionState.Blocked),
            auto("b", SessionState.Working),
            auto("c", SessionState.Working),
            auto("d", SessionState.Done),
        )
        assertEquals("1 waiting · 2 working · 1 completed", inside(rows))
    }

    @Test
    fun anAutomatedRowsSummarySaysWhatHoldsIt() {
        val s = auto("a", SessionState.Done).copy(detail = "asked in the thread")
        assertEquals("asked in the thread", summary(s))
        assertEquals("waiting on chat · asked in the thread", summary(s.copy(automated = Automated(waitingOn = "chat"))))
        assertEquals("not removed: unpushed commits · asked in the thread", summary(s.copy(automated = Automated(kept = "unpushed commits"))))
    }

    @Test
    fun groupsAreOrderedAndNewestFirst() {
        val s = snap(
            sess("old-work", SessionState.Working, 1),
            sess("fin", SessionState.Done, 5),
            sess("ask", SessionState.Blocked, 2),
            sess("new-work", SessionState.Working, 9),
            sess("odd", SessionState.Unknown, 3),
            sess("pin", SessionState.Done, 0).copy(pinned = true),
        )
        assertEquals(
            listOf("# Pinned", "pin", "# Needs input", "ask", "# Working", "new-work", "odd", "old-work", "# Completed", "fin"),
            names(sections(s)),
        )
        assertEquals(Counts(blocked = 1, working = 3, completed = 2), counts(s))
    }

    private fun doing(name: String, state: SessionState, kind: ActivityKind, label: String, started: Long) =
        sess(name, state, started).copy(status = SessionStatus.Idle, activity = Activity(kind, label, since = 7))

    @Test
    fun aTurnStalledOnTheModelApiIsStillRunning() {
        val stalled = doing("s", SessionState.Working, ActivityKind.Stalled, "can't reach the model API, retrying", 8)
        assertTrue(runningTurn(stalled))
        assertTrue(pulses(stalled))
        assertEquals(Group.Working, stateGroup(stalled))
        assertEquals("can't reach the model API, retrying", activityLabel(stalled))
    }

    @Test
    fun aFinishedTurnWithBackgroundWorkIsWorking() {
        // Claude Code says `done` when a turn ends while the subagents and shells it started run on.
        val fanned = doing("fan-out", SessionState.Done, ActivityKind.Background, "waiting on 3 background tasks", 8)
            .copy(finishedAt = 99)
        val fin = sess("fin", SessionState.Done, 3)
        assertEquals(Group.Working, stateGroup(fanned))
        assertEquals("Working", stateLabel(fanned))
        assertTrue(pulses(fanned))
        assertEquals(8L, rowAge(fanned))
        assertEquals(listOf("# Working", "fan-out", "# Completed", "fin"), names(sections(snap(fanned, fin))))
        // Nothing pending any more: done.
        val done = fanned.copy(activity = null)
        assertEquals(Group.Completed, stateGroup(done))
        assertEquals("Done", stateLabel(done))
        assertTrue(!pulses(done))
    }

    @Test
    fun idleAndScheduledSessionsLeaveWorking() {
        val busy = sess("busy", SessionState.Working, 9).copy(status = SessionStatus.Busy)
        val bg = doing("fan-out", SessionState.Working, ActivityKind.Background, "waiting on 2 subagents", 8)
            .copy(detail = "Reviewing the  diff")
        val parked = doing("nightly", SessionState.Working, ActivityKind.Scheduled, "next wake-up daily 08:17", 7)
        val rewakes = doing("rewakes", SessionState.Done, ActivityKind.Scheduled, "", 6)
        val stalled = doing("stalled", SessionState.Working, ActivityKind.Idle, "idle", 5)
        val old = sess("old-agent", SessionState.Working, 4).copy(status = SessionStatus.Idle)
        val fin = sess("fin", SessionState.Done, 3)
        val ask = sess("ask", SessionState.Blocked, 2)
        val future = doing("future", SessionState.Working, ActivityKind.Unknown, "?", 1)
        val asks = sess("asks-while-working", SessionState.Working, 0)
            .copy(status = SessionStatus.Waiting, needs = "Which branch?")
        val s = snap(busy, bg, parked, rewakes, stalled, old, fin, ask, future, asks)
        assertEquals(
            listOf(
                "# Needs input", "ask", "asks-while-working", "# Working", "busy", "fan-out", "old-agent", "future",
                "# Completed", "fin", "# Idle", "stalled", "# Scheduled", "nightly", "rewakes",
            ),
            names(sections(s)),
        )
        assertEquals(Counts(blocked = 2, working = 4, completed = 1, idle = 1, scheduled = 2), counts(s))
        assertEquals("Which branch?", summary(asks))
        assertEquals("Needs input", stateLabel(asks))
        assertTrue(Filter.parse("s:needs").matches(asks))
        assertTrue(!Filter.parse("s:work").matches(asks))
        assertTrue(!Filter.parse("s:work").matches(stalled))
        assertEquals("waiting on 2 subagents · Reviewing the diff", summary(bg))
        assertEquals("next wake-up scheduled", summary(rewakes))
        assertEquals("", summary(old))
        assertEquals("Scheduled", stateLabel(parked))
        assertEquals("Idle", stateLabel(stalled))
        assertEquals("Working", stateLabel(bg))
        assertEquals(7L, rowAge(stalled))
        assertEquals(4L, rowAge(old))
        assertTrue(Filter.parse("s:idle").matches(stalled))
        assertTrue(!Filter.parse("s:idle").matches(busy))
        assertTrue(Filter.parse("s:sched").matches(parked))
    }

    @Test
    fun createdAtOrdersAheadOfTheStartTime() {
        val s = snap(sess("old", SessionState.Working, 100).copy(createdAt = 1), sess("new", SessionState.Working, 50))
        assertEquals(listOf("# Working", "new", "old"), names(sections(s)))
    }

    @Test
    fun stampedSessionsFollowTheStampAndUnstampedComeFirst() {
        val s = snap(
            sess("a", SessionState.Working, 1).copy(order = 5),
            sess("b", SessionState.Working, 2).copy(order = 9),
            sess("c", SessionState.Working, 0),
        )
        assertEquals(listOf("# Working", "c", "b", "a"), names(sections(s)))
    }

    @Test
    fun pinnedFollowThePinList() {
        val s = snap(
            sess("p2", SessionState.Done, 9).copy(pinned = true, pinOrder = 1),
            sess("p1", SessionState.Working, 1).copy(pinned = true, pinOrder = 0),
        )
        assertEquals(listOf("# Pinned", "p1", "p2"), names(sections(s)))
    }

    @Test
    fun hiddenSessionsAreLeftOut() {
        val s = snap(sess("a", SessionState.Done, 1), sess("w", SessionState.Working, 1))
        assertEquals(listOf("# Working", "w"), names(sections(s, hidden = setOf("a"))))
    }

    @Test
    fun folderViewGroupsByFolderAfterPinned() {
        val s = snap(
            sess("a", SessionState.Done, 1).copy(cwd = "/Users/me/git/app"),
            sess("b", SessionState.Working, 2).copy(cwd = "/srv/tool"),
            sess("c", SessionState.Blocked, 3).copy(cwd = "/Users/me/git/app", machine = "other"),
            sess("p", SessionState.Done, 4).copy(pinned = true),
        )
        val secs = sections(s, mode = ViewMode.Folder)
        assertEquals(
            listOf("# Pinned", "p", "# /srv/tool", "b", "# ~/git/app · m", "a", "# ~/git/app · other", "c"),
            names(secs),
        )
        assertTrue(secs.none { it.removable })
    }

    @Test
    fun folderViewGroupsOneProjectAcrossMachinesAndWorktrees() {
        fun at(name: String, machine: String, dir: String, project: String, created: Long) =
            sess(name, SessionState.Working, 0).copy(
                machine = machine,
                createdAt = created,
                projectDir = dir,
                cwd = "$dir/.claude/worktrees/$name",
                project = project,
            )
        val s = snap(
            at("new", "laptop", "/Users/me/git/app", "acme/app", 30),
            at("old", "mini", "/Users/ci/work/app", "acme/app", 10),
            at("mid", "laptop", "/Users/me/git/app", "acme/app", 20),
            at("scout", "laptop", "/Users/me/git", "~/git", 5),
        )
        assertEquals(
            listOf("# ~/git", "scout", "# ~/git/app", "old", "mid", "new"),
            names(sections(s, mode = ViewMode.Folder)),
        )
    }

    @Test
    fun filterParsesPrefixesAndMatches() {
        val f = Filter.parse("s:needs n:Fix  login")
        assertEquals(Filter("login", "needs", "fix"), f)
        val blocked = sess("fix-login", SessionState.Blocked, 1).copy(needs = "which login page?")
        assertTrue(f.matches(blocked))
        assertTrue(!f.matches(blocked.copy(state = SessionState.Working)))
        assertTrue(Filter.parse("s:done").matches(sess("x", SessionState.Done, 1)))
        assertTrue(Filter().isEmpty)
    }

    @Test
    fun summaryPrefersNeedsOnlyWhenBlocked() {
        val s = sess("x", SessionState.Blocked, 1).copy(needs = "pick  one", detail = "editing")
        assertEquals("pick one", summary(s))
        assertEquals("editing", summary(s.copy(state = SessionState.Working)))
    }

    @Test
    fun agesRunFromCreationUntilFinishedThenFromTheFinish() {
        val s = sess("x", SessionState.Working, 1_000).copy(createdAt = 500, finishedAt = 9_000)
        assertEquals(500L, rowAge(s))
        assertEquals(9_000L, rowAge(s.copy(state = SessionState.Done)))
        assertEquals("", age(10_000, null))
        assertEquals("59s", age(59_000, 0))
        assertEquals("2m", age(120_000, 0))
        assertEquals("3h", age(3 * 3_600_000L, 0))
        assertEquals("2d", age(2 * 86_400_000L, 0))
    }

    @Test
    fun prTonesFollowStateAndChecks() {
        assertEquals(PrTone.Merged, prTone(PrInfo(state = "merged")))
        assertEquals(PrTone.Attention, prTone(PrInfo(state = "open", checksFailed = 1)))
        assertEquals(PrTone.Attention, prTone(PrInfo(state = "open", checksPending = 2)))
        assertEquals(PrTone.Passing, prTone(PrInfo(state = "open", checksPassed = 3)))
        assertEquals(PrTone.Muted, prTone(PrInfo(state = "draft")))
    }

    @Test
    fun tildeShortensHomes() {
        assertEquals("~/git/app", tilde("/Users/me/git/app"))
        assertEquals("~/x", tilde("/home/me/x"))
        assertEquals("~", tilde("/Users/me"))
        assertEquals("/srv/x", tilde("/srv/x"))
    }

    @Test
    fun aHomeIsOnlyTheSessionsOwn() {
        fun home(cwd: String, projectDir: String = "") = homeOf(FleetSession("mini-2", "s", "j", cwd = cwd, projectDir = projectDir))
        assertEquals("/home/user", home("/home/user/git/shop"))
        assertEquals("/Users/me", home("/Users/me/git/shop/.claude/worktrees/a", "/Users/me/git/shop"))
        assertNull(home("/home/other/git/shop", "/home/user/git/shop"), "which of the two?")
        assertNull(home("/srv/shop"))
        assertNull(home(""))
        assertEquals("~/git/shop", tilde("/home/user/git/shop", "/home/user"))
        assertEquals("~", tilde("/home/user", "/home/user"))
        assertEquals("/home/other/git/shop", tilde("/home/other/git/shop", "/home/user"))
        assertEquals("/srv/shop-old/git", tilde("/srv/shop-old/git", "/srv/shop"))
        assertEquals("/home/user/git", tilde("/home/user/git", null))
    }

    private val fleet = Snapshot(
        machines = listOf(
            MachineInfo(
                name = "mini-1",
                online = true,
                repos = listOf(Repo("app", "/Users/me/app", "example/app"), Repo("tools", "/Users/me/tools")),
            ),
            MachineInfo(name = "mini-2", online = false, repos = listOf(Repo("other", "/home/me/other"))),
        ),
    )

    @Test
    fun mentionsPickMachineAndRepoWithSubfolder() {
        val t = Targets.of(fleet)
        val r = NewSessionRequest.parse("@MINI-1 fix the @app/backend/api tests @nobody please", t)
        assertEquals("mini-1", r.machine)
        assertEquals("example/app", r.repo)
        assertEquals("backend/api", r.subdir)
        assertEquals("fix the tests @nobody please", r.prompt)
        assertEquals("fix the tests @nobody please", r.name())
        assertEquals("example/app" to null, t.repo("example/app"))
        assertEquals("example/app" to null, t.repo("APP/"))
        assertEquals("tools" to "x", t.repo("tools/x"))
        assertEquals(null, t.repo("other"))
    }

    @Test
    fun nameSkipsImageTagsAndKeepsFiveWords() {
        val r = NewSessionRequest(prompt = "[Image #1] one two [Image #12] three four five six")
        assertEquals("one two three four five", r.name())
    }

    @Test
    fun repoPickingNeedsAChoiceWhenThereAreSeveral() {
        assertTrue(pickRepo(NewSessionRequest(prompt = "x"), fleet).exceptionOrNull()!!.message!!.contains("app, tools"))
        assertEquals("tools" to "sub", pickRepo(NewSessionRequest(repo = "tools", subdir = "sub"), fleet).getOrThrow())
        val one = fleet.copy(machines = listOf(fleet.machines[0].copy(repos = listOf(Repo("solo", "/x")))))
        assertEquals("solo" to null, pickRepo(NewSessionRequest(), one).getOrThrow())
        val choices = repoChoices(fleet)
        assertEquals(listOf("example/app", "tools"), choices.map { it.target })
        assertEquals(listOf("mini-1"), choices[0].machines)
    }

    /** The line under a session's name is plain text: marks for code and bold stood in it. */
    @Test
    fun aRowsLineHasNoMarks() {
        val s = sess("fix", SessionState.Blocked, 1)
        assertEquals("Should next win over the default?", summary(s.copy(needs = "Should `next` win over the **default**?", status = SessionStatus.Waiting)).substringAfterLast(" · "))
        fun row(text: String) = summary(s.copy(needs = text, status = SessionStatus.Waiting)).substringAfterLast(" · ")
        assertEquals("Should I change src/**/*.kt and lib/**/*.ts?", row("Should I change `src/**/*.kt` and `lib/**/*.ts`?"))
        for (same in listOf("src/**/*.kt and lib/**/*.ts", "**/*.kt and **/*.ts", "2**3 or 2**4", "f(**a) or f(**b)", "2 ** 3 ** 4")) assertEquals(same, row(same))
        assertEquals("Check next", flagLine(s.copy(needsYou = NeedsYou(what = "Check `next`", since = 1)), underNeedsInput = true)?.text?.substringBefore(" · "))
        // The search finds what the row shows.
        assertTrue(Filter.parse("check next").matches(s.copy(needsYou = NeedsYou(what = "Check `next`", since = 1))))
    }
}
