package dev.pooltime.core

import dev.pooltime.core.transcript.Item
import dev.pooltime.core.transcript.Picks
import dev.pooltime.core.transcript.ToolCall
import dev.pooltime.core.transcript.ToolResult
import dev.pooltime.core.transcript.answerText
import dev.pooltime.core.transcript.closingChoices
import dev.pooltime.core.transcript.openPlan
import dev.pooltime.core.transcript.openQuestion
import dev.pooltime.core.transcript.questionsOf
import dev.pooltime.core.transcript.textChoices
import dev.pooltime.core.vm.withChoice
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/**
 * `AskUserQuestion` as Claude Code 2.1 writes it (synthetic content, the real shape: questions with
 * header, multiSelect and options with label, description and the newer optional preview), and
 * options written as plain text.
 */
class QuestionTest {
    private val input = Json.parseToJsonElement(
        """
        {"questions": [
          {"question": "Which store should drafts use?", "header": "Store", "multiSelect": false,
           "options": [
             {"label": "SQLite (Recommended)", "description": "Already in the app"},
             {"label": "Files", "description": "One per draft", "preview": "<pre>drafts/1.json</pre>"},
             {"label": "Memory", "description": "Lost on restart"}]},
          {"question": "Which platforms first?", "header": "Platforms", "multiSelect": true,
           "options": [{"label": "Android", "description": ""}, {"label": "iOS", "description": ""}]}
        ]}
        """,
    ) as JsonObject
    private val questions = questionsOf(input)

    private fun ask(id: String, result: ToolResult? = null) = Item.Tool("k$id", ToolCall(id, "AskUserQuestion", input, result))
    private val done = ToolResult("Your questions have been answered", false, 0, null, false)

    @Test
    fun theCurrentShapeIsRead() {
        assertEquals(2, questions.size)
        assertEquals(listOf("SQLite (Recommended)", "Files", "Memory"), questions[0].options.map { it.label })
        assertTrue(questions[0].options[0].recommended)
        assertFalse(questions[0].multiSelect)
        assertTrue(questions[1].multiSelect)
        assertEquals("Platforms", questions[1].header)
    }

    @Test
    fun singleChoiceIsAnOptionOrOther() {
        val q = questions[0]
        var p = Picks().toggle(q, 0, "Files").toggle(q, 0, "Memory")
        assertEquals("Memory", p.answer(q, 0))
        // Choosing "Other" (or typing in it) replaces the option, as a radio group does.
        p = p.typeOther(q, 0, "Postgres")
        assertTrue(p.isOther(0))
        assertFalse(p.isChosen(0, "Memory"))
        assertEquals("Postgres", p.answer(q, 0))
        p = p.toggle(q, 0, "Files")
        assertFalse(p.isOther(0))
        assertEquals("Files", p.answer(q, 0))
    }

    @Test
    fun multiChoiceKeepsSeveralAndOther() {
        val q = questions[1]
        var p = Picks().toggle(q, 1, "Android").toggle(q, 1, "iOS").toggle(q, 1, "Android")
        assertEquals("iOS", p.answer(q, 1))
        p = p.typeOther(q, 1, "Desktop")
        assertEquals("iOS, Desktop", p.answer(q, 1))
        // "Other" switched off keeps its text but does not send it.
        p = p.toggleOther(q, 1)
        assertEquals("iOS", p.answer(q, 1))
    }

    @Test
    fun submitNeedsEveryQuestionAndSendsOneLineEach() {
        var p = Picks().toggle(questions[0], 0, "SQLite (Recommended)")
        assertFalse(p.complete(questions))
        p = p.toggle(questions[1], 1, "Android").toggle(questions[1], 1, "iOS")
        assertTrue(p.complete(questions))
        assertEquals("Store: SQLite (Recommended)\nPlatforms: Android, iOS", answerText(questions, p))
        // One question: the answer alone.
        assertEquals("Files", answerText(questions.take(1), Picks().toggle(questions[0], 0, "Files")))
    }

    @Test
    fun aQuestionIsOpenUntilSomethingOnlyAnAnswerAllows() {
        assertNotNull(openQuestion(listOf(ask("a"))))
        assertNull(openQuestion(listOf(ask("a", done))))
        // A later message from the user, or a finished tool call, means it was dealt with.
        assertNull(openQuestion(listOf(ask("a"), Item.UserText("u", "never mind", 0, null))))
        val bash = Item.Tool("kb", ToolCall("b", "Bash", JsonObject(emptyMap()), ToolResult("ok", false, 0, null, false)))
        assertNull(openQuestion(listOf(ask("a"), bash)))
        // Text and thinking after it do not.
        assertNotNull(openQuestion(listOf(ask("a"), Item.Thinking("t", "hm"))))
        assertNull(openPlan(listOf(ask("a"))))
    }

    @Test
    fun optionsListedInTextBecomeChoices() {
        val text = """
            The cache misses on cold starts. There are three ways to go:

            1. **Warm it at boot.** Costs 200 ms on start.
            2. **Lazy load per screen.** Slower first open.
            3. **Leave it.** Nothing changes.

            Which one should I do?
        """.trimIndent()
        assertEquals(listOf("Warm it at boot", "Lazy load per screen", "Leave it"), textChoices(text))
        assertEquals(
            listOf("Postgres", "SQLite"),
            textChoices("Which database do you prefer?\n\n- Postgres — the server one\n- SQLite: on the device"),
        )
        // The last message, once Claude ended its turn with it.
        assertEquals(3, closingChoices(listOf(Item.AssistantText("a", text, false)))?.size)
        assertNull(closingChoices(listOf(Item.AssistantText("a", text, false), Item.UserText("u", "2", 0, null))))
    }

    @Test
    fun listsThatAreNotAChoiceAreLeftAlone() {
        // Findings followed by a yes/no question.
        assertNull(textChoices("Done:\n\n- Fixed the redirect\n- Added a test\n\nShall I open the PR?"))
        // No question at all.
        assertNull(textChoices("Options:\n1. A\n2. B"))
        // One item, or long items, are not chips.
        assertNull(textChoices("Which one?\n\n1. Only this"))
        assertNull(textChoices("Which approach?\n\n1. " + "x".repeat(80) + "\n2. B"))
        // The question is followed by more prose.
        assertNull(textChoices("Which one?\n\n1. A\n2. B\n\nSome more words.\nAnd more.\nAnd a third line?"))
    }

    @Test
    fun aChoiceFillsTheReply() {
        assertEquals("Leave it", withChoice("", "Leave it"))
        assertEquals("I think\nLeave it", withChoice("I think  ", "Leave it"))
        // Tapped twice.
        assertEquals("Leave it", withChoice("Leave it", "Leave it"))
    }
}
