package dev.pooltime.core

import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.sessions.Counts
import dev.pooltime.core.sessions.Filter
import dev.pooltime.core.sessions.Group
import dev.pooltime.core.sessions.OfflineMark
import dev.pooltime.core.sessions.ViewMode
import dev.pooltime.core.sessions.counts
import dev.pooltime.core.sessions.offlineMark
import dev.pooltime.core.sessions.offlineMarks
import dev.pooltime.core.sessions.offlineMessage
import dev.pooltime.core.sessions.offlineNote
import dev.pooltime.core.sessions.sections
import dev.pooltime.core.util.clockTime
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull

/** Sessions of offline machines: their own group, last, marked offline or reconnecting, never counted. */
class OfflineSessionsTest {
    private val utc: (Long) -> Long = { 0L }

    /** 2026-12-19 15:00 UTC, a Saturday. */
    private val now = 1_797_692_400_000L
    private val hour = 3_600_000L

    private fun sess(id: String, machine: String, state: SessionState = SessionState.Working, since: Long? = null) =
        FleetSession(machine = machine, sessionId = id, name = id, state = state, status = SessionStatus.Busy, startedAt = 1, offlineSince = since)

    private val snap = Snapshot(
        machines = listOf(
            MachineInfo(name = "mini-1", online = true),
            MachineInfo(name = "mini-2", online = false),
            MachineInfo(name = "mini-3", online = true),
        ),
        sessions = listOf(sess("live", "mini-1"), sess("ask", "mini-1", SessionState.Blocked)),
        offlineSessions = listOf(
            sess("away-old", "mini-2", since = now - 2 * hour),
            sess("away-new", "mini-2", SessionState.Blocked, since = now - hour),
            sess("back", "mini-3", since = now - 3 * hour),
        ),
    )

    @Test
    fun offlineRowsAreTheirOwnGroupLastInEitherView() {
        val secs = sections(snap)
        assertEquals(listOf(Group.NeedsInput, Group.Working, Group.Offline), secs.map { it.group })
        val off = secs.last()
        assertEquals("Offline", off.title)
        // The most lately seen first; a blocked one is not "needs input" while away.
        assertEquals(listOf("away-new", "away-old", "back"), off.sessions.map { it.sessionId })
        assertEquals(false, off.removable)
        val folders = sections(snap, mode = ViewMode.Folder)
        assertEquals(Group.Offline, folders.last().group)
        assertEquals(3, folders.last().sessions.size)
        assertEquals(2, folders.dropLast(1).sumOf { it.sessions.size })
    }

    @Test
    fun searchAndHiddenApplyToOfflineRowsToo() {
        assertEquals(listOf("back"), sections(snap, Filter.parse("back")).single().sessions.map { it.sessionId })
        assertEquals(listOf("away-old", "back"), sections(snap, hidden = setOf("away-new")).last().sessions.map { it.sessionId }.sorted())
    }

    @Test
    fun offlineRowsDoNotCount() {
        assertEquals(Counts(blocked = 1, working = 1), counts(snap))
        assertEquals(counts(snap.copy(offlineSessions = emptyList())), counts(snap))
    }

    @Test
    fun marksSayOfflineOrReconnectingByTheMachine() {
        val marks = offlineMarks(snap)
        assertEquals(setOf("away-old", "away-new", "back"), marks.keys)
        assertEquals(OfflineMark("mini-2", now - 2 * hour, reconnecting = false), marks["away-old"])
        assertEquals(OfflineMark("mini-3", now - 3 * hour, reconnecting = true), marks["back"])
        assertNull(offlineMark(snap, snap.sessions[0]))
        assertNull(offlineMark(null, "back"))
        assertEquals("offline since 13:00", offlineNote(marks.getValue("away-old"), now, utc))
        assertEquals("reconnecting…", offlineNote(marks.getValue("back"), now, utc))
        assertEquals("offline", offlineNote(OfflineMark("mini-2", null, false), now, utc))
        assertEquals(
            "mini-2 is offline since 13:00 — this session reconnects when it's back",
            offlineMessage(marks.getValue("away-old"), now, utc),
        )
        assertEquals("mini-3 is back — reconnecting this session…", offlineMessage(marks.getValue("back"), now, utc))
    }

    @Test
    fun aSessionListedAgainIsLiveNotOffline() {
        // The next snapshot has it in `sessions` again (same id).
        val back = snap.copy(
            sessions = snap.sessions + sess("back", "mini-3"),
            offlineSessions = snap.offlineSessions.filter { it.sessionId != "back" },
        )
        assertNull(offlineMark(back, "back"))
        assertEquals(listOf("away-new", "away-old"), sections(back).last().sessions.map { it.sessionId })
        assertEquals(2, counts(back).working)
        // Listed in both (a server between two steps): live wins.
        val both = snap.copy(sessions = snap.sessions + sess("back", "mini-3"))
        assertNull(offlineMark(both, "back"))
        assertEquals(1, sections(both).flatMap { it.sessions }.count { it.sessionId == "back" })
    }

    @Test
    fun clockTimeIsShortTodayAndSaysTheDayOtherwise() {
        assertEquals("15:00", clockTime(now, now, utc))
        assertEquals("00:05", clockTime(now - 15 * hour + 5 * 60_000, now, utc))
        // Yesterday (Friday) and within the week: the weekday.
        assertEquals("Fri 23:59", clockTime(now - 15 * hour - 60_000, now, utc))
        assertEquals("Sun 09:30", clockTime(now - 6 * 24 * hour - 5 * hour - 30 * 60_000, now, utc))
        // A week or more ago: the date.
        assertEquals("12 Dec 15:00", clockTime(now - 7 * 24 * hour, now, utc))
        // The local zone decides the day: 23:30 UTC is already tomorrow at UTC+1.
        val plusOne: (Long) -> Long = { hour }
        assertEquals("00:30", clockTime(now + 8 * hour + 30 * 60_000, now + 9 * hour, plusOne))
    }
}
