package dev.pooltime.core

import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.sessions.SessionFollower
import dev.pooltime.core.sessions.followSession
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** An open session that an agent starts listing under another id is followed, not shown gone. */
class FollowTest {
    private fun s(id: String, job: String = "ae219ff6", machine: String = "mini-1", name: String = "fix login", profile: String? = null) =
        FleetSession(machine = machine, sessionId = id, jobId = job, name = name, profile = profile)

    @Test
    fun aReplyThatWakesAResumedSessionKeepsItOpen() {
        val f = SessionFollower("first-id")
        assertEquals("first-id", f.find(listOf(s("first-id")), 0).session?.sessionId)
        // The reply woke it: the agent lists it under the transcript it runs now.
        val found = f.find(listOf(s("other", job = "job-2"), s("resumed-id")), 1_000)
        assertEquals("resumed-id", found.session?.sessionId)
        assertFalse(found.gone)
        assertEquals("resumed-id", f.id, "commands go to the id it has now")
        // Flipping back is followed too.
        assertEquals("first-id", f.find(listOf(s("first-id")), 2_000).session?.sessionId)
    }

    @Test
    fun missingIsGoneOnlyAfterTheGraceAndANewIdInTimeIsFollowed() {
        val f = SessionFollower("a", graceMs = 5_000)
        f.find(listOf(s("a")), 0)
        val missing = f.find(emptyList(), 10_000)
        assertFalse(missing.gone)
        assertNull(missing.session)
        assertEquals(5_000L, missing.recheckInMs)
        assertEquals(2_000L, f.find(emptyList(), 13_000).recheckInMs)
        // The same job under a new id within the grace: followed.
        assertEquals("b", f.find(listOf(s("b")), 14_000).session?.sessionId)
        // Missing for longer than the grace: gone.
        f.find(emptyList(), 20_000)
        val gone = f.find(emptyList(), 25_000)
        assertTrue(gone.gone)
        assertNull(gone.recheckInMs)
        // No snapshot yet is not gone.
        assertFalse(SessionFollower("x").find(null, 99_999).gone)
    }

    @Test
    fun onlyTheSameJobOnTheSameMachineAndProfileIsTaken() {
        val last = s("a", profile = "claude-work")
        assertNull(followSession(listOf(s("b", machine = "mini-2", profile = "claude-work")), "a", last))
        assertNull(followSession(listOf(s("b", profile = null)), "a", last))
        assertNull(followSession(listOf(s("b", job = "other", profile = "claude-work")), "a", last))
        assertEquals("b", followSession(listOf(s("b", profile = "claude-work")), "a", last)?.sessionId)
        // Never seen: nothing to follow.
        assertNull(followSession(listOf(s("b")), "a", null))
    }

    @Test
    fun aRemovedSessionIsNeverSwappedForOneThatWasListedAlready() {
        // A is removed; B, another session with the same name, was listed all along: replies,
        // stops and removals must not go to B.
        val f = SessionFollower("a", graceMs = 5_000)
        val a = s("a", job = "")
        val b = s("b", job = "")
        f.find(listOf(a, b), 0)
        f.find(listOf(a, b), 500) // the same snapshot again
        val after = f.find(listOf(b), 1_000)
        assertNull(after.session)
        assertEquals("a", f.id)
        assertTrue(f.find(listOf(b), 7_000).gone)
        // The same with job ids: another job's row listed before is never taken either.
        val g = SessionFollower("x")
        g.find(listOf(s("x", job = "j1"), s("y", job = "j1", profile = "other")), 0)
        assertNull(g.find(listOf(s("y", job = "j1", profile = "other")), 1_000).session)
    }

    @Test
    fun withoutJobIdsOnlyASingleSessionWithTheNameIsTaken() {
        val last = s("a", job = "")
        assertEquals("b", followSession(listOf(s("b", job = "")), "a", last)?.sessionId)
        assertNull(followSession(listOf(s("b", job = ""), s("c", job = "")), "a", last), "two with that name: neither")
        assertNull(followSession(listOf(s("b", job = "", name = "other")), "a", last))
    }
}
