package dev.pooltime.core

import dev.pooltime.core.fixtures.Fixtures
import dev.pooltime.core.proto.ActivityKind
import dev.pooltime.core.proto.CommandOutcome
import dev.pooltime.core.proto.ErrorBody
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.JoinCode
import dev.pooltime.core.proto.JoinResponse
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.sessions.Group
import dev.pooltime.core.sessions.groupOf
import dev.pooltime.core.sessions.prsOf
import dev.pooltime.core.sessions.sections
import dev.pooltime.core.sessions.summary
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue

/**
 * The fixtures come from the server's own Rust types (`tests/it/mobile_fixtures.rs`), so these
 * tests fail when the protocol changes in a way this app does not read.
 */
class ProtocolFixturesTest {
    private val snap = FleetJson.decodeFromString(Snapshot.serializer(), Fixtures.snapshotJson)

    @Test
    fun snapshotMachines() {
        assertEquals(listOf("mini-1", "mini-2"), snap.machines.map { it.name })
        val m = snap.machines[0]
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
            listOf(Group.Pinned, Group.NeedsInput, Group.Working, Group.Idle, Group.Completed, Group.Scheduled),
            secs.map { it.group },
        )
        assertEquals(snap.sessions.size, secs.sumOf { it.sessions.size })
        assertTrue(secs[0].sessions.all { groupOf(it) == Group.Pinned })
        assertTrue(snap.sessions.all { prsOf(it).size >= it.prs.size })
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
}
