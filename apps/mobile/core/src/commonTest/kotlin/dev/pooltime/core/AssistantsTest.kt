package dev.pooltime.core

import dev.pooltime.core.needs.NeedAnswer
import dev.pooltime.core.needs.Need
import dev.pooltime.core.lists.Given
import dev.pooltime.core.lists.GivenStep
import dev.pooltime.core.lists.OnLists
import dev.pooltime.core.lists.OwnerList
import dev.pooltime.core.lists.assistants
import dev.pooltime.core.lists.parseList
import dev.pooltime.core.lists.underWay
import dev.pooltime.core.proto.Activity
import dev.pooltime.core.proto.ActivityKind
import dev.pooltime.core.proto.AlertsWith
import dev.pooltime.core.proto.Automated
import dev.pooltime.core.proto.FlagSource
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

    /** The row's number is the alert's: each question, and each thing that one of its sessions stands at. */
    @Test
    fun aRowCountsWhatTheAlertCounts() {
        fun at(id: String, list: String = "a", waits: Boolean = true) = session(id).copy(alertsWith = AlertsWith(list, "$list-1", waits))
        fun asking(id: String, needs: String) = at(id).copy(state = SessionState.Blocked, needs = needs)
        val flagged = at("flag").copy(needsYou = NeedsYou(what = "plug the phone in", since = 1))
        val prompts = asking("prompts", "approve Bash: ls").copy(promptHooks = listOf("p1", "p2"))
        val dialog = asking("dialog", "answer: Which colour?").copy(dialog = "t1", dialogHook = "t1")
        fun open(questions: Int, vararg s: FleetSession) = assistants(listOf(list("a", questions = questions)), OnLists(), Snapshot(sessions = s.toList())).single()
        assertEquals(2, open(2, at("a-1")).open)
        assertEquals(6, open(2, at("a-1"), flagged, prompts, dialog, at("works", waits = false), at("other", list = "b"), session("own").copy(state = SessionState.Blocked)).open)
        // What waits only at its sessions counts, and the row waits.
        open(0, at("a-1", waits = false), dialog).let { assertTrue(it.open == 1 && it.waits) }
        // Its own dialog is one more; what it only wrote is about its questions, and alone is said in words.
        assertEquals(3, open(2, asking("a-1", "answer: Which?").copy(dialog = "t2")).open)
        assertEquals(2, open(2, asking("a-1", "Have a look?")).open)
        assertEquals(3, open(2, asking("a-1", "approve ExitPlanMode")).open)
        fun flag(source: FlagSource) = at("a-1").copy(needsYou = NeedsYou(what = "send feedback", source = source, since = 1))
        assertEquals(listOf(2, 3), listOf(FlagSource.Agent, FlagSource.Shell).map { open(2, flag(it)).open })
        // Away, nobody can answer that.
        val away = asking("a-1", "answer: Which?").copy(offlineSince = 1)
        assertEquals(2, assistants(listOf(list("a", questions = 2)), OnLists(), Snapshot(offlineSessions = listOf(away))).single().open)
        open(0, asking("a-1", "Have a look?")).let { assertTrue(it.open == 0 && it.waits) }
        // Paused it speaks for none of them, and from an older server nobody says so.
        assertEquals(2, open(2, session("a-1"), prompts.copy(alertsWith = null)).open)
    }

    /** What was answered on its page is no longer counted; what was refused waits again. */
    @Test
    fun whatWasAnsweredThereIsNotCounted() {
        val s = session("x").copy(needsYou = NeedsYou(what = "look", since = 1), alertsWith = AlertsWith("a", "a-1", waits = true, since = 7))
        val snap = Snapshot(sessions = listOf(session("a-1"), s))
        fun open(step: GivenStep) = assistants(listOf(list("a")), OnLists(), snap, listOf(NeedAnswer("a", "x", "k", Need.Flag(1), "id", "Done", "Done", "look", since = 7, step = step))).single().open
        for (step in listOf(GivenStep.Holding, GivenStep.Going, GivenStep.There)) assertEquals(0, open(step), "$step")
        assertEquals(1, open(GivenStep.Failed))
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

    /** A session of its that counts itself isn't counted once more with it; an automated one has only that. */
    @Test
    fun whatItsSessionsWaitForCountsOnce() {
        for ((automated, pinned) in listOf(null to false, Automated() to false, Automated() to true)) {
            val s = session("x").copy(pinned = pinned, state = SessionState.Blocked, needs = "approve Bash: ls", automated = automated, alertsWith = AlertsWith("a", "a-1", waits = true))
            val snap = Snapshot(sessions = listOf(session("a-1"), s))
            val all = assistants(listOf(list("a")), OnLists(), snap)
            assertEquals(1, all.single().open)
            assertEquals(1, counts(snap, all).blocked, "$automated, pinned $pinned")
        }
    }

    /** What an assistant's own session stands at counts while somebody can answer it, its questions also when it is away. */
    @Test
    fun anAssistantThatIsAwayCountsForItsQuestionsOnly() {
        val stuck = session("a-1").copy(state = SessionState.Blocked, needs = "answer: Which?")
        for (questions in listOf(0, 2)) {
            fun blocked(snap: Snapshot) = counts(snap, assistants(listOf(list("a", questions = questions)), OnLists(), snap)).blocked
            assertEquals(1, blocked(Snapshot(sessions = listOf(stuck))))
            assertEquals(minOf(1, questions), blocked(Snapshot(offlineSessions = listOf(stuck.copy(offlineSince = 1)))))
        }
    }
}
