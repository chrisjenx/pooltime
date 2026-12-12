package dev.pooltime.core

import dev.pooltime.core.notify.WaitingWatcher
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.Snapshot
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
