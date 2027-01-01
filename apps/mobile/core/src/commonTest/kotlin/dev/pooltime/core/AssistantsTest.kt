package dev.pooltime.core

import dev.pooltime.core.lists.Given
import dev.pooltime.core.lists.GivenStep
import dev.pooltime.core.lists.OnLists
import dev.pooltime.core.lists.OwnerList
import dev.pooltime.core.lists.assistants
import dev.pooltime.core.lists.parseList
import dev.pooltime.core.lists.underWay
import dev.pooltime.core.proto.Activity
import dev.pooltime.core.proto.ActivityKind
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.NeedsYou
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.sessions.counts
import kotlinx.serialization.json.JsonObject
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue

class AssistantsTest {
    private fun list(id: String, running: String = "on", questions: Int = 0, stands: List<String> = emptyList(), session: String? = "$id-1"): OwnerList = parseList(
        """{"id":"$id","profile":"claude","about":{"title":"$id","running":"$running"${session?.let { ""","assistant":"$it"""" }.orEmpty()}},
            "questions":{${(1..questions).joinToString(",") { """"Q$it":{"open":true,"text":"$it?","at":$it}""" }}},
            "requests":{${stands.withIndex().joinToString(",") { (i, s) -> """"R$i":{"title":"$i","stands":{"at":"$s","since":1}}""" }}}}""",
    )

    private fun session(id: String) = FleetSession(sessionId = id, name = id, state = SessionState.Working, activity = Activity(ActivityKind.Active))
    private fun given(list: String, q: String, step: GivenStep) = Given(list, q, "?", JsonObject(emptyMap()), picked = 1, label = "Yes", step = step)

    @Test
    fun onlyThoseThatWork() {
        val lists = listOf(list("a"), list("b", "paused"), list("c", "off"), list("d", "setting_up"), list("e", session = null))
        assertEquals(listOf("a", "b"), assistants(lists, OnLists(), null).map { it.list.id })
    }

    /** Its session goes by another id after a while, and may be on a machine that is away. */
    @Test
    fun itsSessionIsFoundByAnyId() {
        val snap = Snapshot(sessions = listOf(session("new").copy(otherIds = listOf("a-1"))), offlineSessions = listOf(session("b-1")))
        val all = assistants(listOf(list("a"), list("b"), list("c")), OnLists(), snap)
        assertEquals(listOf("new", "b-1", "c-1"), all.map { it.id })
        assertTrue(all[0].goesBy("a-1") && all[0].goesBy("new") && !all[0].goesBy("b-1"))
    }

    /** One that was answered here waits no more, but for an answer that was refused. */
    @Test
    fun anAnsweredQuestionWaitsNoMore() {
        val lists = listOf(list("a", questions = 4), list("b", questions = 1))
        val on = OnLists(listOf(given("a", "Q1", GivenStep.Holding), given("a", "Q2", GivenStep.There), given("a", "Q3", GivenStep.Failed)))
        val all = assistants(lists, on, null)
        assertEquals(listOf("Q3", "Q4"), all[0].asks.map { it.question.id })
        assertEquals(listOf("Q1"), all[1].asks.map { it.question.id })
    }

    @Test
    fun aRowSaysWhatIsUnderWay() {
        assertEquals("nothing under way", underWay(list("a", stands = listOf("done", "not_started", "found"))))
        assertEquals("2 under way", underWay(list("a", stands = listOf("stage", "in_work", "done"))))
        assertEquals("3 under way, 1 stands still", underWay(list("a", stands = listOf("stage", "still", "in_work"))))
        assertEquals("paused · 2 under way, 2 stand still", underWay(list("a", "paused", stands = listOf("still", "still"))))
    }

    /** Each counts once, for its list or for itself, and one whose session isn't there for its list. */
    @Test
    fun anAssistantCountsForWhatItAsks() {
        val flagged = session("c-1").copy(needsYou = NeedsYou(what = "plug the phone in", since = 1))
        val snap = Snapshot(sessions = listOf(session("a-1"), session("b-1"), flagged, session("x").copy(state = SessionState.Blocked)))
        val all = assistants(listOf(list("a", questions = 3), list("b"), list("c"), list("away", questions = 1)), OnLists(), snap)
        assertEquals(4, counts(snap, all).blocked)
        assertEquals(1, counts(snap, all).working)
        assertEquals(2, counts(snap).blocked)
    }
}
