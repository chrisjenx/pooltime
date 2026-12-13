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
    private fun live(vararg s: FleetSession) = dev.pooltime.core.repo.SessionsState(snapshot = Snapshot(sessions = s.toList()))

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
    }

    private fun kotlinx.coroutines.test.TestScope.setup(foreground: Boolean, on: Boolean = true): Triple<kotlinx.coroutines.flow.MutableStateFlow<dev.pooltime.core.repo.SessionsState>, kotlinx.coroutines.flow.MutableStateFlow<Boolean>, Pair<Recorder, dev.pooltime.core.notify.WaitingNotifications>> {
        val states = kotlinx.coroutines.flow.MutableStateFlow(dev.pooltime.core.repo.SessionsState())
        val fg = kotlinx.coroutines.flow.MutableStateFlow(foreground)
        val rec = Recorder()
        val w = dev.pooltime.core.notify.WaitingNotifications(states, { on }, rec, backgroundScope, fg)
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
