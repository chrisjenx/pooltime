package dev.pooltime.core

import dev.pooltime.core.notify.WaitingWatcher
import dev.pooltime.core.proto.Activity
import dev.pooltime.core.proto.ActivityKind
import dev.pooltime.core.proto.Automated
import dev.pooltime.core.proto.FlagSource
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.NeedsYou
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionState.Blocked
import dev.pooltime.core.proto.SessionState.Done
import dev.pooltime.core.proto.SessionState.Working
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.sessions.Counts
import dev.pooltime.core.sessions.Filter
import dev.pooltime.core.sessions.Group
import dev.pooltime.core.sessions.ProfileCount
import dev.pooltime.core.sessions.ViewMode
import dev.pooltime.core.sessions.atWork
import dev.pooltime.core.sessions.counts
import dev.pooltime.core.sessions.fit
import dev.pooltime.core.sessions.flagBlocks
import dev.pooltime.core.sessions.flagLine
import dev.pooltime.core.sessions.flagNote
import dev.pooltime.core.sessions.groupOf
import dev.pooltime.core.sessions.inside
import dev.pooltime.core.sessions.needsInput
import dev.pooltime.core.sessions.needsOwner
import dev.pooltime.core.sessions.profileCounts
import dev.pooltime.core.sessions.pulses
import dev.pooltime.core.sessions.rowAge
import dev.pooltime.core.sessions.runningTurn
import dev.pooltime.core.sessions.sections
import dev.pooltime.core.sessions.stateGroup
import dev.pooltime.core.sessions.stateLabel
import dev.pooltime.core.sessions.stillWorking
import dev.pooltime.core.sessions.workGroup
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

private const val PHONE = "Plug in your iPhone"

/** The rules of `src/fleet/view/model.rs` for flagged sessions, on the cases of its `tests/flags.rs`. */
class NeedsYouTest {
    private fun sess(name: String, state: SessionState, detail: String? = null) =
        FleetSession(machine = "m", sessionId = name, name = name, state = state, startedAt = 1, detail = detail)

    private fun FleetSession.flagged(what: String = PHONE, blocked: Boolean = false, source: FlagSource = FlagSource.Agent) =
        copy(needsYou = NeedsYou(what, blocked, source, since = 50))

    private fun FleetSession.doing(kind: ActivityKind, label: String = "") = copy(activity = Activity(kind, label, since = 7))

    private fun snap(vararg s: FleetSession) = Snapshot(sessions = s.toList())

    private val tests = sess("device tests", Working, "Running the unit tests on the simulator")
        .doing(ActivityKind.Background, "waiting on 1 background shell")

    private fun FleetSession.line(under: Boolean = true) = flagLine(this, under)?.let { it.text + it.tail }

    @Test
    fun aFlaggedWorkingSessionNeedsInput() {
        assertEquals(Group.Working, stateGroup(tests))
        val s = tests.flagged()
        assertEquals(Group.NeedsInput, stateGroup(s))
        assertEquals(Group.NeedsInput, groupOf(s))
        assertEquals(Group.Working, workGroup(s))
        assertEquals(listOf("Needs input"), sections(snap(s)).map { it.title })
        assertEquals(Counts(blocked = 1), counts(snap(s)))
        // A reply to it is a message, not an answer.
        assertTrue(needsOwner(s) && !needsInput(s))
        // Its own work goes on, whatever the list says of it.
        assertTrue(runningTurn(s.doing(ActivityKind.Active)) && atWork(s))
    }

    @Test
    fun itsSummarySaysWhatIsNeeded() {
        val s = tests.flagged()
        assertNull(tests.line())
        assertEquals("Plug in your iPhone · still working", s.line())
        assertEquals("Send feedback on the cart mock", sess("mock", Done).flagged("Send feedback on the cart mock", blocked = true, source = FlagSource.Shell).line())
        // Outside Needs input no header says it.
        assertEquals("needs you: Plug in your iPhone · still working", s.line(under = false))
        // The age is the flag's; the text holds none.
        assertEquals(50L, rowAge(s))
        assertEquals(1L, rowAge(tests))
    }

    @Test
    fun aQuestionAndAFlagShareTheRow() {
        val s = sess("push setup", Blocked).copy(needs = "Which bundle id should the test build use?").flagged("Add the APNs key to Bitwarden")
        assertEquals("Add the APNs key to Bitwarden · Which bundle id should the test build use?", s.line())
        assertFalse(stillWorking(s) || pulses(s))
        assertEquals("Needs input", stateLabel(s))
        // Answered: the flag stays, and the session works again.
        assertEquals("Add the APNs key to Bitwarden · still working", s.copy(state = Working, needs = null).line())
    }

    @Test
    fun stillWorkingIsTheServersRule() {
        assertFalse(stillWorking(tests), "no flag")
        assertFalse(flagBlocks(tests), "no flag")
        val s = sess("a", Working).flagged()
        assertTrue(stillWorking(s))
        assertFalse(stillWorking(s.flagged(blocked = true)), "it says so")
        assertFalse(stillWorking(s.copy(status = SessionStatus.Waiting)), "it is at a question")
        for (state in listOf(Done, SessionState.Stopped, SessionState.Failed)) {
            assertFalse(stillWorking(s.copy(state = state)), "$state: it came to rest")
            assertTrue(stillWorking(s.copy(state = state).doing(ActivityKind.Background)), "$state")
        }
        for ((kind, works) in listOf(
            ActivityKind.Active to true,
            ActivityKind.Background to true,
            ActivityKind.Stalled to true,
            ActivityKind.Unknown to true,
            ActivityKind.Idle to false,
            ActivityKind.Scheduled to false,
        )) assertEquals(works, stillWorking(s.doing(kind)), "$kind")
        // A shell's flag says itself whether anything else is pending.
        assertTrue(stillWorking(sess("a", Done).flagged(source = FlagSource.Shell)))
        assertTrue(stillWorking(s.flagged(source = FlagSource.Shell).doing(ActivityKind.Idle)))
        assertFalse(stillWorking(sess("a", Done).flagged(blocked = true, source = FlagSource.Shell).doing(ActivityKind.Background)))
        // A source this build doesn't know counts as the agent's.
        assertFalse(stillWorking(sess("a", Done).flagged(source = FlagSource.Unknown)))
    }

    @Test
    fun theDotPulsesOnlyWithStillWorking() {
        val waits = tests.flagged(blocked = true, source = FlagSource.Shell)
        for (s in listOf(tests.flagged(), waits, sess("b", Done).flagged(), sess("c", Working).doing(ActivityKind.Idle).flagged(source = FlagSource.Shell))) {
            assertEquals(s.line()!!.endsWith(" · still working"), pulses(s), "$s")
        }
        // The script that waits runs all the same: its call isn't shown as given up.
        assertTrue(!pulses(waits) && atWork(waits))
        // The title line's word: at work, or waiting.
        assertEquals("Working", stateLabel(tests.flagged()))
        assertEquals("Needs input", stateLabel(waits))
    }

    @Test
    fun pinnedAndAutomatedOnesStayInTheirGroups() {
        val pinned = tests.copy(name = "pinned", pinned = true).flagged()
        val auto = tests.copy(name = "nightly", automated = Automated()).flagged()
        val s = snap(pinned, auto, tests)
        assertEquals(listOf("Pinned", "Working", "Automated"), sections(s).map { it.title })
        assertEquals(Counts(blocked = 1, working = 1, automated = 1), counts(s))
        assertEquals("1 waiting", inside(listOf(auto)))
    }

    @Test
    fun flagsAndQuestionsShareOneOrder() {
        val s = snap(
            sess("asks", Blocked).copy(order = 3),
            tests.flagged().copy(order = 2),
            sess("asks too", Blocked).copy(order = 1),
        )
        assertEquals(listOf("asks", "device tests", "asks too"), sections(s).single().sessions.map { it.name })
    }

    @Test
    fun theSearchFollowsTheGroupAndKnowsBothTexts() {
        val s = tests.flagged()
        for (f in listOf("s:needs", "s:waiting", "s:input", "your iphone", "unit tests on the sim")) assertTrue(Filter.parse(f).matches(s), f)
        assertFalse(Filter.parse("s:working").matches(s))
        assertEquals(listOf("device tests"), sections(snap(s, sess("other", Working)), Filter.parse("s:needs"), ViewMode.Folder).flatMap { it.sessions }.map { it.name })
    }

    @Test
    fun aProfileCountsItsFlaggedSessions() {
        val s = snap(tests.flagged().copy(profile = "p"), tests.copy(profile = "p"), tests.flagged().copy(profile = "p", automated = Automated()))
        assertEquals(listOf(ProfileCount("p", "p", needYou = 1, working = 1)), profileCounts(s))
    }

    @Test
    fun aLongWhatKeepsStillWorkingUntilTooLittleIsLeftOfIt() {
        val s = tests.flagged("Unlock the iPhone, tap Trust on the dialog and keep it plugged in until the device tests have run on both devices")
        fun at(width: Int, under: Boolean = true) = flagLine(s, under)!!.fit { it.length <= width }
        assertEquals("Unlock the iPhone, tap… · still working", at(39))
        assertEquals("Unlock the iPhone, … · still working", at(36))
        // Under 20 characters of it left: the tail goes, and the row cuts the rest itself.
        assertEquals(s.needsYou!!.what, at(35))
        assertEquals("needs you: Unlock the iPhone, tap… · still working", at(50, under = false))
        assertEquals(s.needsYou!!.what + " · still working", at(200))
        // Short enough whole: nothing to cut.
        assertEquals("$PHONE · still working", flagLine(tests.flagged(), true)!!.fit { it.length <= 35 })
    }

    @Test
    fun theNoteSaysHowLongAndWhoReadIt() {
        val hour = 3_600_000L
        val f = NeedsYou(PHONE, since = hour)
        assertEquals("for 7h", flagNote(f, 8 * hour))
        assertEquals("for 7h · read from a waiting script", flagNote(f.copy(source = FlagSource.Shell), 8 * hour))
        assertEquals("for 7h", flagNote(f.copy(source = FlagSource.Unknown), 8 * hour))
    }

    @Test
    fun aSnapshotWithoutTheFieldStillParses() {
        fun parse(flag: String) = FleetJson.decodeFromString(Snapshot.serializer(), """{"sessions":[{"session_id":"a","state":"working"$flag}]}""").sessions.single()
        assertNull(parse("").needsYou)
        assertEquals(Group.Working, stateGroup(parse("")))
        assertNull(parse(""","needs_you":null""").needsYou)
        assertEquals(
            NeedsYou(PHONE, blocked = true, FlagSource.Shell, shellId = "b1", since = 9),
            parse(""","needs_you":{"what":"$PHONE","blocked":true,"source":"shell","shell_id":"b1","since":9}""").needsYou,
        )
        // Left out: not blocked. A newer server's source and fields are no reason to drop the list.
        assertEquals(
            NeedsYou(PHONE, blocked = false, FlagSource.Unknown, since = 9),
            parse(""","needs_you":{"what":"$PHONE","source":"calendar","since":9,"more":1}""").needsYou,
        )
    }
}

class NeedsYouAlertsTest {
    private val quiet = FleetSession(machine = "m", sessionId = "a", name = "device tests", state = Working)
    private val flag = NeedsYou(PHONE, since = 5)

    /** What [WaitingWatcher] says of each snapshot after the first: the alerts' texts, and who settled. */
    private fun watch(first: FleetSession, vararg then: FleetSession): List<Pair<List<String>, List<String>>> {
        val w = WaitingWatcher()
        w.next(Snapshot(sessions = listOf(first)))
        return then.map { s -> w.next(Snapshot(sessions = listOf(s))).let { (alerts, ended) -> alerts.map { it.body } to ended } }
    }

    private val nothing = emptyList<String>() to emptyList<String>()

    @Test
    fun aNewFlagAlertsOnceAndClearsWhenSettled() {
        val up = quiet.copy(needsYou = flag)
        assertEquals(
            listOf(listOf("Needs you: $PHONE") to emptyList(), nothing, nothing, emptyList<String>() to listOf("a"), nothing),
            // Blocking its session is no news of the flag.
            watch(quiet, up, up, up.copy(needsYou = flag.copy(blocked = true)), quiet, quiet),
        )
        // Up already when the stream starts: no alert, but it still clears.
        assertEquals(listOf(nothing, emptyList<String>() to listOf("a")), watch(up, up, quiet))
        // Other words, or the same raised again: news.
        assertEquals(listOf(listOf("Needs you: Unlock it") to emptyList<String>()), watch(up, up.copy(needsYou = flag.copy(what = "Unlock it"))))
        assertEquals(1, watch(up, up.copy(needsYou = flag.copy(since = 6))).single().first.size)
    }

    @Test
    fun aFlagAndAQuestionAlertOnce() {
        val both = quiet.copy(state = Blocked, needs = "Which one?", needsYou = flag)
        val asks = both.copy(needsYou = null)
        val up = quiet.copy(needsYou = flag)
        assertEquals(listOf(listOf("Needs you: $PHONE") to emptyList(), nothing), watch(quiet, both, both))
        // One after the other: each is news, and the notification stays until both are settled.
        assertEquals(
            listOf(listOf("Which one?") to emptyList(), nothing, emptyList<String>() to listOf("a")),
            watch(up, both, up, quiet),
        )
        assertEquals(listOf(nothing, emptyList<String>() to listOf("a")), watch(both, asks, quiet))
    }

    @Test
    fun aShellsFlagBehindTheAgentsIsNoNewsAgain() {
        val shell = NeedsYou("Approve the deploy", blocked = true, FlagSource.Shell, "b1", since = 3)
        val fromShell = quiet.copy(needsYou = shell)
        assertEquals(
            listOf(listOf("Needs you: $PHONE") to emptyList<String>(), nothing),
            watch(fromShell, quiet.copy(needsYou = flag), fromShell),
        )
        // Started over, it is the same wait.
        assertEquals(listOf(nothing), watch(fromShell, quiet.copy(needsYou = shell.copy(shellId = "b2", since = 9))))
    }

    @Test
    fun anAutomatedSessionsFlagIsNoAlertAndUntaggingItIsNoNews() {
        val auto = quiet.copy(automated = Automated())
        assertEquals(listOf(nothing, nothing), watch(auto, auto.copy(needsYou = flag), quiet.copy(needsYou = flag)))
    }

    @Test
    fun aFlagOutlastsItsMachineGoingOffline() {
        val w = WaitingWatcher()
        val up = quiet.copy(needsYou = flag)
        w.next(Snapshot(sessions = listOf(up)))
        val off = Snapshot(offlineSessions = listOf(up.copy(offlineSince = 9)))
        assertEquals(emptyList(), w.next(off).second)
        assertEquals(emptyList(), w.next(Snapshot(sessions = listOf(up))).first)
        // Settled while it is away: the notification goes all the same.
        w.next(off)
        assertEquals(listOf("a"), w.next(Snapshot(offlineSessions = listOf(quiet.copy(offlineSince = 9)))).second)
    }

    @Test
    fun aDismissalOnItsWayIsNoNewsWhenItComesBack() {
        val up = quiet.copy(needsYou = flag)
        val hidden = quiet.copy(dismissed = flag)
        assertEquals(listOf(nothing, nothing, emptyList<String>() to listOf("a")), watch(up, hidden, up, quiet))
    }
}
