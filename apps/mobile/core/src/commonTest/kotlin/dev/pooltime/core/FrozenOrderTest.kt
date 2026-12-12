package dev.pooltime.core

import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.sessions.Section
import dev.pooltime.core.sessions.freeze
import dev.pooltime.core.sessions.sections
import kotlin.test.Test
import kotlin.test.assertEquals

class FrozenOrderTest {
    private fun sess(name: String, state: SessionState, started: Long, summary: String? = null) =
        FleetSession(machine = "m", sessionId = name, name = name, state = state, startedAt = started, detail = summary)

    private fun layout(secs: List<Section>) = secs.map { it.title to it.sessions.map { s -> s.sessionId } }

    @Test
    fun thawed_the_fresh_order_wins() {
        val shown = sections(Snapshot(sessions = listOf(sess("a", SessionState.Working, 1), sess("b", SessionState.Working, 2))))
        val fresh = sections(Snapshot(sessions = listOf(sess("a", SessionState.Blocked, 1), sess("b", SessionState.Working, 2))))
        assertEquals(fresh, freeze(shown, fresh, frozen = false))
    }

    @Test
    fun frozen_no_row_moves_but_each_shows_its_latest_data() {
        val shown = sections(Snapshot(sessions = listOf(sess("a", SessionState.Working, 1), sess("b", SessionState.Working, 2), sess("c", SessionState.Working, 3))))
        // b starts waiting (would move to "Needs input" at the top) and a gets a new summary.
        val fresh = sections(
            Snapshot(sessions = listOf(sess("a", SessionState.Working, 1, "new work"), sess("b", SessionState.Blocked, 2), sess("c", SessionState.Working, 3))),
        )
        val out = freeze(shown, fresh, frozen = true)
        assertEquals(layout(shown), layout(out))
        val rows = out.flatMap { it.sessions }.associateBy { it.sessionId }
        assertEquals(SessionState.Blocked, rows["b"]!!.state)
        assertEquals("new work", rows["a"]!!.detail)
    }

    @Test
    fun frozen_a_removed_row_stays_until_thaw_and_new_rows_go_to_the_end_of_their_section() {
        val shown = sections(Snapshot(sessions = listOf(sess("a", SessionState.Working, 1), sess("b", SessionState.Working, 2))))
        val fresh = sections(Snapshot(sessions = listOf(sess("b", SessionState.Working, 2), sess("n", SessionState.Working, 9), sess("w", SessionState.Blocked, 8))))
        val out = freeze(shown, fresh, frozen = true)
        // Existing rows keep their places (a stays, stale); the new working session is appended after them;
        // a brand-new section goes after the shown ones, so nothing above a finger moves.
        assertEquals(listOf("Working" to listOf("b", "a", "n"), "Needs input" to listOf("w")), layout(out))
    }
}
