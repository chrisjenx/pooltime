package dev.pooltime.core

import dev.pooltime.core.needs.DONE
import dev.pooltime.core.needs.END
import dev.pooltime.core.needs.endOf
import dev.pooltime.core.needs.Need
import dev.pooltime.core.needs.YES
import dev.pooltime.core.needs.needOf
import dev.pooltime.core.needs.opens
import dev.pooltime.core.needs.readNeed
import dev.pooltime.core.needs.stillNeeds
import dev.pooltime.core.proto.Activity
import dev.pooltime.core.proto.ActivityKind
import dev.pooltime.core.proto.AskedOption
import dev.pooltime.core.proto.AskedQuestion
import dev.pooltime.core.proto.Belongs
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.LastMessage
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.NeedsYou
import dev.pooltime.core.proto.OpenPlan
import dev.pooltime.core.proto.OpenQuestion
import dev.pooltime.core.proto.Peek
import dev.pooltime.core.proto.PeekWrote
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.ShownFile
import dev.pooltime.core.proto.Snapshot
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** What a session waits with, and what of it is shown on its assistant's page. */
class NeedsTest {
    private val s = FleetSession(
        machine = "mini", sessionId = "s1", jobId = "j1", name = "cart cards", cwd = "/home/user/shop", projectDir = "/home/user/shop",
        state = SessionState.Blocked, activity = Activity(ActivityKind.Active), detail = "", createdAt = 1, profile = "claude",
        status = SessionStatus.Idle, needs = "answer: Which card?",
    )
    private val flag = NeedsYou(what = "Look at the card", since = 50)
    private val plan = OpenPlan(id = "p1", text = "1. Draw it")

    private fun asking(text: String, line: String? = "Which card?", choices: List<String> = listOf("red", "**blue**"), rest: String = "Both are drawn.") = Peek(
        last = LastMessage("m1", text, listOf(ShownFile("card", "/home/user/shop/card.png"), ShownFile("notes", "/home/user/shop/notes.md"), ShownFile("site", "https://example.com/a.png"))),
        wrote = PeekWrote("Which card?", line, choices, rest),
    )

    @Test
    fun whatItWaitsWithAsTheViewSaysIt() {
        assertTrue(needOf(s.copy(needs = "Which card?")) is Need.Text)
        assertEquals(Need.Flag(50), needOf(s.copy(needsYou = flag)))
        assertEquals(Need.Plan("p1"), needOf(s.copy(plan = plan, needsYou = flag)))
        assertEquals(Need.Prompt, needOf(s.copy(promptHooks = listOf("h"), plan = plan)))
        assertEquals(Need.Prompt, needOf(s.copy(needs = "approve Bash: make", needsYou = flag)))
        assertEquals(Need.Dialog("d1"), needOf(s.copy(dialog = "d1", needsYou = flag)))
        // A flag that is over is none, and what it asks in its text is next.
        assertTrue(needOf(s.copy(needs = "Which card?", needsYou = flag.copy(ended = true))) is Need.Text)
        // Its script may be started again in a moment: an answer held for it still goes.
        assertTrue(stillNeeds(s.copy(needsYou = flag.copy(ended = true)), Need.Flag(50)))
        assertFalse(stillNeeds(s.copy(needsYou = flag.copy(since = 51, ended = true)), Need.Flag(50)))
        // Several dialogs, or one that isn't known yet, are only in the session.
        assertNull(needOf(s.copy(dialogs = true)))
        assertNull(needOf(s.copy(needs = "Which card?", status = SessionStatus.Waiting)))
        assertNull(needOf(s.copy(needs = "Which card?", dialogEnded = true)))
    }

    private fun fleet(server: List<String>, machine: List<String>) = Snapshot(machines = listOf(MachineInfo(name = "mini", online = true, capabilities = machine)), serverCapabilities = server)

    @Test
    fun anOlderServerOrMachineKeepsTodaysLink() {
        val server = listOf(ServerCapability.PEEK_WROTE, Capability.REPLY_ONCE, Capability.REPLY_AS_SHOWN)
        val machine = listOf(Capability.PEEK_WROTE, Capability.REPLY_ONCE, Capability.SHOWN_ANSWERS)
        assertTrue(opens(fleet(server, machine), s, Need.Flag(50)))
        assertTrue(opens(fleet(server, machine), s, Need.Dialog("d1")))
        for (gone in listOf(ServerCapability.PEEK_WROTE, Capability.REPLY_ONCE)) assertFalse(opens(fleet(server - gone, machine), s, Need.Flag(50)), gone)
        for (gone in listOf(Capability.PEEK_WROTE, Capability.REPLY_ONCE)) assertFalse(opens(fleet(server, machine - gone), s, Need.Flag(50)), gone)
        // A dialog's answer is held against what was shown, or it isn't given from here.
        assertFalse(opens(fleet(server, machine - Capability.SHOWN_ANSWERS), s, Need.Dialog("d1")))
        assertFalse(opens(fleet(server - Capability.REPLY_AS_SHOWN, machine), s, Need.Dialog("d1")))
    }

    @Test
    fun aQuestionInTextShowsItsChoicesAndPictures() {
        val r = readNeed(s, needOf(s)!!, asking("…"))
        assertEquals("Which card?", r.title)
        assertEquals("Both are drawn.", r.wrote)
        assertEquals(listOf("red", "**blue**"), r.options)
        // Pictures on its machine, and nothing else.
        assertEquals(listOf("/home/user/shop/card.png"), r.pictures.map { it.path })
        assertEquals("m1" to "Which card?", r.last to r.line)
        assertNull(r.shut)
    }

    @Test
    fun withoutALastMessageNothingTakesAnAnswer() {
        val r = readNeed(s, needOf(s)!!, Peek(wrote = PeekWrote("Which card?", null, emptyList(), "x")))
        assertTrue(r.shut!!.contains("can’t be answered here"))
        assertTrue(r.options.isEmpty())
    }

    @Test
    fun aFlagShowsItsWordsAndWhatWasWrittenLast() {
        val r = readNeed(s.copy(needsYou = flag), Need.Flag(50), asking("I moved the price up."))
        assertEquals("Needs you: Look at the card", r.title)
        assertEquals("I moved the price up.", r.wrote)
        assertEquals(listOf(DONE), r.options)
        assertEquals("Look at the card", r.about)
    }

    @Test
    fun aPlanGetsNoYesWhileOnlyItsStartCanBeRead() {
        val cut = s.copy(plan = plan.copy(cut = true))
        val only = readNeed(cut, Need.Plan("p1"), Peek())
        assertEquals("1. Draw it", only.wrote)
        assertTrue(only.options.isEmpty())
        val whole = readNeed(cut, Need.Plan("p1"), Peek(plan = OpenPlan("p1", "1. Draw it\n2. Ship it")))
        assertEquals("1. Draw it\n2. Ship it", whole.wrote)
        assertEquals(listOf(YES), whole.options)
        // Another plan's text is not this one's.
        assertTrue(readNeed(cut, Need.Plan("p1"), Peek(plan = OpenPlan("p2", "Delete it all"))).options.isEmpty())
    }

    @Test
    fun aDialogIsReadOnlyWhenItIsTheOneItWaitsAt() {
        val questions = listOf(AskedQuestion("Ship it?", options = listOf(AskedOption("Yes", "now"))))
        val peek = Peek(question = OpenQuestion("d1", questions), belongs = listOf(Belongs("It is built.")))
        val r = readNeed(s.copy(dialog = "d1"), Need.Dialog("d1"), peek)
        assertEquals("Ship it?", r.title)
        assertEquals("It is built.", r.wrote)
        assertEquals("d1", r.call?.id)
        assertEquals("Ship it?" to listOf("Yes"), r.shown.single().let { q -> q.question to q.options.map { it.label } })
        assertTrue(readNeed(s.copy(dialog = "d2"), Need.Dialog("d2"), peek).shut != null)
    }

    /** Choices that come with a picture of what they would look like are picked where that shows. */
    @Test
    fun aDialogWithPreviewsIsAnsweredOnlyInTheSession() {
        val questions = listOf(AskedQuestion("Which layout?", options = listOf(AskedOption("One page", preview = "[====]"), AskedOption("Two steps"))))
        val r = readNeed(s.copy(dialog = "d1"), Need.Dialog("d1"), Peek(question = OpenQuestion("d1", questions)))
        assertEquals("Which layout?", r.title)
        assertTrue(r.shut!!.contains("previews"), r.shut)
        assertNull(r.call)
    }

    @Test
    fun anOfflineOrMovingMachineSaysSo() {
        assertTrue(readNeed(s.copy(offlineSince = 5), needOf(s)!!, asking("…")).shut!!.contains("mini is offline"))
    }

    /** What a session wrote shows by its end, where the question stands. */
    @Test
    fun longTextShowsItsEnd() {
        assertEquals("Short." to false, endOf("Short."))
        val old = "word ".repeat(100).trim()
        assertEquals("… The last part.\n\nAnd this." to true, endOf("$old\n\nThe last part.\n\nAnd this."))
        val (one, cut) = endOf(old)
        assertTrue(cut && one.startsWith("… word") && one.length <= END + 2, one)
    }
}
