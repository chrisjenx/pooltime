package dev.pooltime.core

import dev.pooltime.core.fixtures.Fixtures
import dev.pooltime.core.proto.ActivityKind
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.CommandOutcome
import dev.pooltime.core.proto.ErrorBody
import dev.pooltime.core.proto.FlagSource
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.JoinCode
import dev.pooltime.core.proto.JoinResponse
import dev.pooltime.core.proto.NeedsYou
import dev.pooltime.core.proto.SessionNews
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.proto.Weights
import dev.pooltime.core.vm.Started
import dev.pooltime.core.vm.suggestionText
import dev.pooltime.core.vm.weightLine
import dev.pooltime.core.sessions.Group
import dev.pooltime.core.sessions.counts
import dev.pooltime.core.sessions.flagLine
import dev.pooltime.core.sessions.groupOf
import dev.pooltime.core.sessions.OfflineMark
import dev.pooltime.core.sessions.offlineMark
import dev.pooltime.core.sessions.prsOf
import dev.pooltime.core.sessions.sections
import dev.pooltime.core.sessions.summary
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

/**
 * The fixtures come from the server's own Rust types (`tests/it/mobile_fixtures.rs`), so these
 * tests fail when the protocol changes in a way this app does not read.
 */
class ProtocolFixturesTest {
    private val snap = FleetJson.decodeFromString(Snapshot.serializer(), Fixtures.snapshotJson)

    @Test
    fun snapshotUpdateProblem() {
        val p = snap.updateProblem!!
        assertEquals("mini-1: update to 1.71.0 failed", p.title)
        assertTrue(p.body.startsWith("1 other machine waits. Run pooltime fleet update"), p.body)
        assertEquals("1.71.0", p.version)
        assertTrue(!p.offline)
    }

    @Test
    fun snapshotMachines() {
        assertEquals(listOf("mini-1", "mini-2"), snap.machines.map { it.name })
        val m = snap.machines[0]
        val restart = m.restart!!
        assertEquals(listOf(3, 0, 8), listOf(restart.resumed, restart.toCome, restart.others))
        assertEquals(420_000L, restart.downMs)
        assertEquals("remove it", restart.failed.single().next)
        val usage = m.load.usage!!
        assertEquals(listOf(5.5, 60, 0.5), listOf(usage.cores, usage.secs, usage.otherCores))
        val group = usage.groups.single()
        assertEquals(listOf("ios simulator", "iPhone 17", "app", "nav"), listOf(group.kind, group.detail, group.project, group.worktree))
        assertEquals(listOf(5.0, 3L shl 30, 40), listOf(group.cores, group.memBytes, group.procs))
        assertEquals(1, group.sharedWith.size)
        assertTrue(group.session != null && group.device != null && group.leftBehind && group.warning != null)
        assertTrue(m.online)
        assertTrue(m.repos.any { it.project == "example/app" })
        assertTrue(m.repos.any { it.project == null })
        assertTrue("reply" in m.capabilities && "dispatch" in m.capabilities)
        assertTrue(m.resources.commands.isNotEmpty())
        assertTrue(!snap.machines[1].online)
    }

    @Test
    fun snapshotSessionsCoverEveryState() {
        val states = snap.sessions.map { it.state }.toSet()
        assertEquals(setOf(SessionState.Working, SessionState.Blocked, SessionState.Done, SessionState.Failed, SessionState.Stopped), states)
        val blocked = snap.sessions.single { it.state == SessionState.Blocked }
        assertEquals(SessionStatus.Waiting, blocked.status)
        assertTrue(!blocked.needs.isNullOrBlank())
        val done = snap.sessions.first { it.prs.size == 2 }
        assertTrue(done.finishedAt != null && done.pr != null)
        assertTrue(done.prs.any { it.state == "merged" } && done.prs.any { it.checksFailed == 1 && it.checksPending == 1 })
        val pinned = snap.sessions.single { it.pinned }
        assertEquals(0, pinned.pinOrder)
        assertEquals("blue", pinned.color)
        assertTrue(pinned.worktreeBranch != null)
        assertTrue(snap.sessions.any { it.order != null })
        assertTrue(snap.sessions.any { it.degraded })
        assertTrue(snap.sessions.any { it.machine == "mini-2" && it.project == "example/app" })
        // A session with a field this build doesn't know still parses.
        assertTrue(snap.sessions.any { it.name == "from a newer agent" })
        snap.sessions.forEach { assertEquals(it.sessionId.take(8), it.jobId) }
    }

    @Test
    fun snapshotGroupsLikeTheTerminalView() {
        val secs = sections(snap)
        assertEquals(
            listOf(Group.Pinned, Group.NeedsInput, Group.Working, Group.Completed, Group.Idle, Group.Scheduled, Group.Automated, Group.Offline),
            secs.map { it.group },
        )
        assertEquals(snap.sessions.size + snap.offlineSessions.size, secs.sumOf { it.sessions.size })
        assertTrue(secs[0].sessions.all { groupOf(it) == Group.Pinned })
        assertTrue(snap.sessions.all { prsOf(it).size >= it.prs.size })
    }

    @Test
    fun snapshotAutomatedTagParses() {
        val tagged = snap.sessions.single { it.automated != null }
        assertEquals("feedback item", tagged.name)
        assertEquals("chat", tagged.automated?.waitingOn)
        assertEquals(null, tagged.automated?.kept)
    }

    @Test
    fun snapshotFlagsParse() {
        val flagged = snap.sessions.filter { it.needsYou != null }
        assertEquals(listOf("device tests", "mock review"), flagged.map { it.name })
        assertEquals(NeedsYou("Plug in your iPhone", blocked = false, FlagSource.Agent, since = 1796048576760), flagged[0].needsYou)
        assertEquals(NeedsYou("Send feedback on the cart mock", blocked = true, FlagSource.Shell, "b1", since = 1796071376760, ended = true), flagged[1].needsYou)
        assertEquals("Plug in your iPhone · still working", flagLine(flagged[0], true)?.let { it.text + it.tail })
        assertTrue(flagged.all { groupOf(it) == Group.NeedsInput })
    }

    @Test
    fun snapshotNewsParses() {
        val told = snap.sessions.filter { it.news != null }.associate { it.name to it.news }
        assertEquals(
            mapOf(
                "add dark mode" to SessionNews("Dark mode is on your phone", at = 1796073416760000, seen = true),
                "fan out review" to SessionNews("The first half is reviewed · Two findings so far", at = 1796073656760000),
            ),
            told,
        )
        assertEquals(1, counts(snap).news)
    }

    @Test
    fun snapshotHomeFolderSizeAndCleanup() {
        assertTrue(Capability.HOME_FOLDER in snap.machines[0].capabilities)
        assertTrue(Capability.HOME_FOLDER !in snap.machines[1].capabilities)
        assertEquals(50331648L, snap.sessions.single { it.name == "rename utils" }.folderBytes)
        assertEquals("worktree removed (PR #42 merged)", snap.sessions.single { it.name == "add dark mode" }.cleaned)
        // Neither on other sessions, nor from older servers.
        assertTrue(snap.sessions.count { it.folderBytes != null } == 1)
        assertTrue(snap.sessions.count { it.cleaned != null } == 1)
    }

    @Test
    fun snapshotOfflineSessionsParse() {
        val row = snap.offlineSessions.single()
        assertEquals("mini-2", row.machine)
        assertEquals("watch the release channel", row.name)
        assertEquals(1796071976760, row.offlineSince)
        assertTrue(snap.sessions.none { it.sessionId == row.sessionId })
        assertTrue(snap.sessions.all { it.offlineSince == null })
        // mini-2 is offline in the fixture: offline, not reconnecting.
        assertEquals(OfflineMark("mini-2", 1796071976760, reconnecting = false), offlineMark(snap, row))
        // An older server sends none.
        assertEquals(emptyList(), FleetJson.decodeFromString(Snapshot.serializer(), """{"machines":[],"sessions":[]}""").offlineSessions)
    }

    @Test
    fun snapshotActivityParsesAndOlderAgentsFallBack() {
        val parked = snap.sessions.single { it.name == "morning triage" }
        assertEquals(ActivityKind.Scheduled, parked.activity?.kind)
        assertEquals("17 8 * * *", parked.activity?.wake)
        assertTrue(parked.activity?.since != null)
        assertEquals(Group.Scheduled, groupOf(parked))
        assertEquals("next wake-up daily 08:17 · Triaged 4 new issues", summary(parked))
        val fanOut = snap.sessions.single { it.name == "fan out review" }
        assertEquals(Group.Working, groupOf(fanOut))
        // An older agent: no activity, grouped by state alone.
        val old = snap.sessions.single { it.name == "tidy scripts" }
        assertEquals(null, old.activity)
        assertEquals(Group.Working, groupOf(old))
        val stalled = snap.sessions.single { it.name == "stalled refactor" }
        assertEquals(Group.Idle, groupOf(stalled))
        assertEquals("idle", summary(stalled))
    }

    @Test
    fun joinCodeMatchesItsDecodedFields() {
        val expected = FleetJson.decodeFromString(JoinCode.serializer(), Fixtures.joinCodeJson)
        assertEquals(expected, JoinCode.decode(Fixtures.joinCodeTxt))
    }

    @Test
    fun joinResponseAndCommandAnswers() {
        val j = FleetJson.decodeFromString(JoinResponse.serializer(), Fixtures.joinResponseJson)
        assertEquals("admin", j.role)
        assertTrue(j.token.startsWith("ptf_"))
        val o = FleetJson.decodeFromString(CommandOutcome.serializer(), Fixtures.commandOutcomeJson)
        assertEquals("mini-1", o.machine)
        assertTrue(o.result.ok)
        assertEquals("a1b2c3d4", o.result.jobId)
        val e = FleetJson.decodeFromString(ErrorBody.serializer(), Fixtures.commandErrorJson)
        assertEquals("no online machine has that session", e.error)
    }

    @Test
    fun dispatchSaysWhereAndWhy() {
        val o = FleetJson.decodeFromString(CommandOutcome.serializer(), Fixtures.dispatchOutcomeJson)
        val p = o.placement!!
        assertEquals("mini-1", p.machine)
        assertEquals("all_busy", p.rule)
        assertEquals(8.0, p.busy)
        assertEquals(6.0, p.capacity)
        assertEquals(10, p.cores)
        assertTrue(p.memFreeBytes!! > Int.MAX_VALUE)
        val started = Started(o.machine, o.result.sessionId, p)
        assertTrue(started.headline.startsWith("Placed on mini-1: all busy"), started.headline)
        assertTrue(started.warning!!.contains("over capacity"))
        // An older server: no placement, only where.
        val old = FleetJson.decodeFromString(CommandOutcome.serializer(), Fixtures.commandOutcomeJson)
        assertNull(old.placement)
        assertEquals("Started on mini-1", Started(old.machine, old.result.sessionId, old.placement).headline)
        assertNull(Started(old.machine, null, null).warning)
    }

    @Test
    fun snapshotPlacementRoleCapacityAndMemoryPressure() {
        val placed = snap.sessions.single { it.name == "fix login redirect" }
        assertEquals("least_loaded", placed.placement?.rule)
        assertTrue(placed.placement!!.summary.startsWith("mini-1: least loaded"))
        assertNull(placed.placement!!.warning)
        assertTrue(snap.sessions.any { it.placement == null })
        val m = snap.machines[0]
        assertEquals("heavy", m.role)
        assertEquals(6, m.capacity)
        assertEquals(false, m.load.memPressure)
        // An older agent says none of it.
        assertNull(snap.machines[1].role)
        assertNull(snap.machines[1].capacity)
        assertNull(snap.machines[1].load.memPressure)
    }

    @Test
    fun weightsListParsesAndReads() {
        val w = FleetJson.decodeFromString(Weights.serializer(), Fixtures.weightsJson)
        assertTrue(w.canApply)
        assertEquals(listOf("app", "example/tools", "web"), w.weights.map { it.project })
        val app = w.weights[0]
        assertEquals("medium", app.weightClass)
        assertEquals(3.0, app.suggested)
        assertEquals("heavy", app.suggestedClass)
        assertEquals("medium (2.0) · costs 3.1 · 9 sessions", weightLine(app))
        assertEquals("heavy (3.0)", suggestionText(app))
        val web = w.weights[2]
        assertNull(web.observed)
        assertNull(suggestionText(web))
        assertEquals("medium (2.0) · default · 0 sessions", weightLine(web))
    }
}
