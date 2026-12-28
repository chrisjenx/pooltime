package dev.pooltime.core

import dev.pooltime.core.net.ApiError
import dev.pooltime.core.outbox.DialogAnswer
import dev.pooltime.core.outbox.Failure
import dev.pooltime.core.outbox.OutMessage
import dev.pooltime.core.outbox.OutState
import dev.pooltime.core.outbox.answeredElsewhere
import dev.pooltime.core.outbox.arrivals
import dev.pooltime.core.outbox.isCommand
import dev.pooltime.core.outbox.saying
import dev.pooltime.core.outbox.dialogAnswers
import dev.pooltime.core.outbox.failureOf
import dev.pooltime.core.transcript.Item
import dev.pooltime.core.transcript.NoticeKind
import dev.pooltime.core.transcript.Picks
import dev.pooltime.core.transcript.Question
import dev.pooltime.core.transcript.QuestionOption
import dev.pooltime.core.transcript.ToolCall
import dev.pooltime.core.transcript.ToolResult
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/** A message goes from the device only for the prompt that is it: anything else would lose it. */
class ArrivalsTest {
    private val t0 = 1_796_119_200_000 // 2026-12-01T10:00:00Z

    private fun m(id: String, text: String, after: String? = "a0", known: Set<String> = emptySet(), tries: Int = 1, state: OutState = OutState.Taken) =
        OutMessage(id, "s1", text = text, createdAt = t0, tries = tries, state = state, after = after, known = known)

    private fun said(key: String, text: String, at: String? = "2026-12-01T10:00:05Z", images: Int = 0) = Item.UserText(key, text, images, at)
    private val a0 = Item.AssistantText("a0", "Done.", false)

    @Test
    fun aMessageIsThePromptThatSaysTheSame() {
        assertEquals(mapOf("m1" to "u1"), arrivals(listOf(m("m1", "Also  rename the tab ")), listOf(a0, said("u1", "Also rename the tab"))))
    }

    @Test
    fun anotherPromptIsNotTakenForIt() {
        // Typed in a terminal, or sent from another device, while this one waits.
        val rows = listOf(a0, said("u1", "Stop, use the other branch"))
        assertEquals(emptyMap(), arrivals(listOf(m("m1", "Also rename the tab")), rows))
        // Nor one that only says much the same.
        val longer = said("u2", "Make sure the first pass runs on the small set, and later ones on the full set")
        assertEquals(emptyMap(), arrivals(listOf(m("m1", "Make sure the first pass runs on the small set")), listOf(a0, longer)))
    }

    @Test
    fun aRewrittenPromptIsIt() {
        val long = (1..400).joinToString(" ") { "word$it" }
        assertEquals(mapOf("m1" to "u1"), arrivals(listOf(m("m1", long)), listOf(a0, said("u1", long.take(1_500)))))
        assertEquals(mapOf("m1" to "u1"), arrivals(listOf(m("m1", "The key is sk-made-up")), listOf(a0, said("u1", "The key is •••"))))
    }

    @Test
    fun theSameWordsFromBeforeAreNotIt() {
        val old = said("u0", "Yes", at = "2026-12-01T09:00:00Z")
        assertEquals(emptyMap(), arrivals(listOf(m("m1", "Yes", known = setOf("u0"))), listOf(old, a0)))
        // Sent before the conversation was loaded: told by the time.
        assertEquals(emptyMap(), arrivals(listOf(m("m1", "Yes", after = null)), listOf(old, a0)))
        assertEquals(mapOf("m1" to "u1"), arrivals(listOf(m("m1", "Yes", after = null)), listOf(old, a0, said("u1", "Yes"))))
    }

    @Test
    fun eachPromptIsOneMessage() {
        val two = listOf(m("m1", "Yes"), m("m2", "Yes"))
        assertEquals(mapOf("m1" to "u1"), arrivals(two, listOf(a0, said("u1", "Yes"))))
        assertEquals(mapOf("m1" to "u1", "m2" to "u2"), arrivals(two, listOf(a0, said("u1", "Yes"), said("u2", "Yes"))))
    }

    @Test
    fun oneThatWasNeverSentHasNotArrived() {
        assertEquals(emptyMap(), arrivals(listOf(m("m1", "Yes", tries = 0, state = OutState.Waiting)), listOf(a0, said("u1", "Yes"))))
    }

    @Test
    fun anAnswerIsInItsQuestionsResult() {
        fun asked(result: String?, question: String = "Which color?") = Item.Tool("q", ToolCall("t1", "AskUserQuestion", asking(question), result?.let { ToolResult(it, false, 0, null, false) }))
        val mine = m("m1", "Red").copy(card = "t1", dialog = "t1", answers = listOf(DialogAnswer("Which color?", listOf("Red"))))
        assertEquals(emptyMap(), arrivals(listOf(mine), listOf(a0, asked(null))))
        assertEquals(mapOf("m1" to "q"), arrivals(listOf(mine), listOf(a0, asked("""The user answered: "Which color?"="Red""""))))
        // Answered in a terminal with something else: this one did not arrive.
        assertEquals(emptyMap(), arrivals(listOf(mine), listOf(a0, asked("""The user answered: "Which color?"="Blue""""))))
        assertEquals(emptyMap(), arrivals(listOf(mine), listOf(a0, asked("""The user answered: "Which color?"="Dark Red""""))))
        // Nor when the question names what this one says.
        val or = "Deploy to Staging or Production?"
        val staging = mine.copy(text = "Staging", answers = listOf(DialogAnswer(or, listOf("Staging"))))
        assertEquals(emptyMap(), arrivals(listOf(staging), listOf(a0, asked("""The user answered: "$or"="Production"""", or))))
        assertEquals(mapOf("m1" to "q"), arrivals(listOf(staging), listOf(a0, asked("""The user answered: "$or"="Production, Staging"""", or))))
        // Typed in the composer while it was open.
        val typed = m("m1", "Neither, stop").copy(card = "t1", dialog = "t1")
        assertEquals(mapOf("m1" to "q"), arrivals(listOf(typed), listOf(a0, asked("""The user answered: "Which color?"="Neither, stop""""))))
        // It was queued instead, and handed over later.
        assertEquals(mapOf("m1" to "u1"), arrivals(listOf(mine), listOf(a0, asked("Blue"), said("u1", "Red"))))
    }

    private fun asking(question: String) = Json.decodeFromString<JsonObject>("""{"questions":[{"question":"$question","options":[]}]}""")

    @Test
    fun aPlansAnswerIsThereOnceThePlanIsSettled() {
        fun plan(result: String?) = Item.Tool("p", ToolCall("t1", "ExitPlanMode", JsonObject(emptyMap()), result?.let { ToolResult(it, false, 0, null, false) }))
        val yes = m("m1", "Yes, go ahead with the plan.").copy(card = "t1", plan = true)
        assertEquals(emptyMap(), arrivals(listOf(yes), listOf(a0, plan(null))))
        assertEquals(mapOf("m1" to "p"), arrivals(listOf(yes), listOf(a0, plan("User has approved your plan."))))
        // One that never went was not what settled it.
        val waits = yes.copy(state = OutState.Waiting)
        assertEquals(emptyMap(), arrivals(listOf(waits), listOf(a0, plan("User has approved your plan."))))
        assertTrue(answeredElsewhere(waits, listOf(a0, plan("User has approved your plan."))))
    }

    /** A message that never left the device isn't in the conversation, whatever someone typed there. */
    @Test
    fun whatNeverWentIsNeverThere() {
        val waits = m("m1", "continue", state = OutState.Waiting)
        assertEquals(emptyMap(), arrivals(listOf(waits), listOf(a0, said("u1", "continue"))))
        assertEquals(emptyMap(), arrivals(listOf(waits.copy(state = OutState.Refused)), listOf(a0, said("u1", "continue"))))
        // Nor what was typed in a terminal a moment before it went.
        val soon = waits.copy(state = OutState.Sending, maybe = true, firstTry = t0 + 60_000)
        assertEquals(emptyMap(), arrivals(listOf(soon), listOf(a0, said("u1", "continue"))))
        // It waited for an hour before it went: what was typed until then isn't it.
        val went = waits.copy(maybe = true, firstTry = t0 + 3_600_000)
        assertEquals(emptyMap(), arrivals(listOf(went), listOf(a0, said("u1", "continue"))))
        assertEquals(mapOf("m1" to "u2"), arrivals(listOf(went), listOf(a0, said("u1", "continue"), said("u2", "continue", at = "2026-12-01T11:00:02Z"))))
    }

    /** The same word was typed in a terminal two minutes before, and this device hadn't loaded that yet. */
    @Test
    fun aPromptFromJustBeforeIsNotOneThatMayNotHaveArrived() {
        val before = said("u1", "continue", at = "2026-12-01T09:58:00Z")
        for (s in listOf(OutState.Sending, OutState.Unsure)) {
            assertEquals(emptyMap(), arrivals(listOf(m("m1", "continue", after = null, state = s)), listOf(before, a0)))
        }
        // The session has it: the clocks differ.
        assertEquals(mapOf("m1" to "u1"), arrivals(listOf(m("m1", "continue", after = null)), listOf(before, a0)))
        // On screen when it was sent, masked: not it either.
        assertEquals(setOf("u2"), saying(listOf(said("u2", "Use ••• here")), "Use sk-made-up here"))
    }

    @Test
    fun whatWaitedTogetherArrivesAsOnePrompt() {
        val three = listOf(m("m1", "One"), m("m2", "Two"), m("m3", "Three"))
        assertEquals(mapOf("m1" to "u1", "m2" to "u1"), arrivals(three, listOf(a0, said("u1", "One\nTwo"))))
        assertEquals(emptyMap(), arrivals(three, listOf(a0, said("u1", "One Two and more"))))
    }

    @Test
    fun wordsOnAPlanAreThereOnlyWhereItsResultHasThem() {
        fun plan(result: String) = Item.Tool("p", ToolCall("t1", "ExitPlanMode", JsonObject(emptyMap()), ToolResult(result, false, 0, null, false)))
        val no = m("m1", "No, keep planning: start with the tests").copy(card = "t1", plan = true)
        assertEquals(emptyMap(), arrivals(listOf(no), listOf(a0, plan("User has approved your plan."))))
        assertEquals(mapOf("m1" to "p"), arrivals(listOf(no), listOf(a0, plan("The user said: start with the tests"))))
    }

    @Test
    fun muchTheSameIsNotTheSame() {
        fun shows(text: String, row: String) = arrivals(listOf(m("m1", text)), listOf(a0, said("u1", row))).isNotEmpty()
        assertFalse(shows("yes", "use •••"))
        assertFalse(shows("Use the old key for this", "Use ••• for that"))
        assertTrue(shows("Use sk-made-up-1 and then sk-made-up-2 here", "Use ••• and then ••• here"))
        // One word of eleven is another.
        val eleven = "Run the whole suite on staging now and tell me about"
        assertFalse(shows("$eleven failures", "$eleven successes"))
        // A file's tag, with where it landed.
        assertTrue(shows("Please look at [File #1: a.mp4] and say what is wrong with it today", "Please look at [File #1: .pooltime-uploads/a.mp4] and say what is wrong with it today"))
    }

    @Test
    fun picksAreAnswersByQuestion() {
        val opts = listOf(QuestionOption("Red", null, false), QuestionOption("Blue", null, false))
        val qs = listOf(Question("Which color?", "Color", false, opts), Question("Which others?", null, true, opts), Question("Why?", null, false, opts))
        val picks = Picks().toggle(qs[0], 0, "Red").toggle(qs[1], 1, "Blue").typeOther(qs[1], 1, " Green ")
        assertEquals(
            listOf(DialogAnswer("Which color?", listOf("Red")), DialogAnswer("Which others?", listOf("Blue"), "Green")),
            dialogAnswers(qs, picks),
        )
    }

    @Test
    fun whatAFailureSaysOfTheMessage() {
        assertEquals(Failure.NotSent, failureOf(ApiError.Server(404, "machine mini-1 is offline (or still reconnecting)")))
        assertEquals(Failure.Maybe, failureOf(ApiError.Server(504, "machine mini-1 did not answer in time")))
        assertEquals(Failure.Maybe, failureOf(ApiError.Server(200, "mini-1: could not send the reply")))
        assertEquals(Failure.Maybe, failureOf(ApiError.Unreachable(Exception("timeout"))))
        assertEquals(Failure.Final, failureOf(ApiError.Server(400, "too long")))
        assertEquals(Failure.Final, failureOf(ApiError.Server(409, "mini-1 is too old for this")))
        assertEquals(Failure.NotSent, failureOf(ApiError.Server(409, "the session is moving", "try_again")))
        assertEquals(Failure.Final, failureOf(ApiError.Server(409, "a picked label has a hidden part", "hidden_label")))
        assertEquals(Failure.Over, failureOf(ApiError.Server(409, "moved on", "moved_on")))
        assertEquals(Failure.NotSent, failureOf(ApiError.Unauthorized("x")))
    }

    @Test
    fun imageTagsDoNotStopAMatch() {
        assertEquals(mapOf("m1" to "u1"), arrivals(listOf(m("m1", "[Image #1]\nHere is how it looks")), listOf(a0, said("u1", "Here is how it looks", images = 1))))
        // Only an image: as an image, or as the tag an older agent wrote for it; never any prompt.
        assertEquals(mapOf("m1" to "u1"), arrivals(listOf(m("m1", "[Image #1]")), listOf(a0, said("u1", "", images = 1))))
        assertEquals(mapOf("m1" to "u1"), arrivals(listOf(m("m1", "[Image #1]")), listOf(a0, said("u1", "[Image #1] [Image: source: /tmp/x/ab-1.jpg]"))))
        assertEquals(emptyMap(), arrivals(listOf(m("m1", "[Image #1]")), listOf(a0, said("u1", "Stop"))))
    }

    @Test
    fun aSlashCommandArrivesAsItsNote() {
        val c = m("m1", "/compact keep the plan").copy(takenAt = t0)
        assertEquals(mapOf("m1" to "c1"), arrivals(listOf(c), listOf(a0, Item.Notice("c1", NoticeKind.Command, "/compact keep the plan"))))
        assertTrue(isCommand("/compact keep the plan") && isCommand("/clear") && isCommand("/plugin:do-it now"))
        assertFalse(isCommand("/tmp/shot.png looks wrong") || isCommand("Compact it") || isCommand("/ is the root"))
    }

    @Test
    fun onlyAPersonsWordsAreIt() {
        val rows = listOf(a0, Item.AssistantText("a1", "ship it", false), Item.Notice("n1", NoticeKind.TaskNote, "ship it"), said("h1", "ship it").copy(person = false))
        assertEquals(emptyMap(), arrivals(listOf(m("m1", "ship it")), rows))
    }
}
