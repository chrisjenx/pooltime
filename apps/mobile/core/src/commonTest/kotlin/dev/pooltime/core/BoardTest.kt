package dev.pooltime.core

import dev.pooltime.core.board.AnswerStep
import dev.pooltime.core.board.BoardAnswer
import dev.pooltime.core.board.BoardInfo
import dev.pooltime.core.board.BoardQuestion
import dev.pooltime.core.board.BoardUnreadable
import dev.pooltime.core.board.DetailPart
import dev.pooltime.core.board.Ticket
import dev.pooltime.core.board.boardLine
import dev.pooltime.core.board.boardOf
import dev.pooltime.core.board.boardTag
import dev.pooltime.core.board.detailParts
import dev.pooltime.core.board.parseBoard
import dev.pooltime.core.board.slow
import dev.pooltime.core.board.standLine
import dev.pooltime.core.board.waitingSessions
import dev.pooltime.core.proto.Automated
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.vm.BoardItem
import dev.pooltime.core.vm.Stand
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Reading a session's `board.json`, and what its row says of it. */
class BoardTest {
    private val full = """
        {"v": 1, "title": "shop", "at": 1798400000, "new": {"x": 1}, "questions": [
          {"id": "Q29", "text": "Build the card like this?", "detail": "**All** of it", "why": "Less to read, as you asked.",
           "at": 1798396000, "from": {"name": "Shop: cards", "session": "s-cards"}, "prepared": true, "state": "open",
           "options": [{"label": "Yes", "send": "Q29: 1", "pick": true, "description": ""}, {"label": "No", "send": "Q29: 2"}],
           "own_words": "Q29: ", "pictures": [{"path": "/home/user/a/1.png", "caption": "After", "said": "bigger please"}],
           "said": [{"text": "bigger please", "where": "Shop: cards"}], "page": "/home/user/a/index.html", "later": true}
        ]}
    """

    @Test
    fun readsTheContractsExample() {
        val b = parseBoard(full)
        assertEquals("shop", b.title)
        val q = b.questions.single()
        assertEquals("Q29", q.id)
        assertEquals(1798396000_000, q.at, "seconds in the file, ms here")
        assertEquals("s-cards", q.from?.session)
        assertTrue(q.open && q.prepared)
        assertEquals("Q29: 1", q.reply(q.options[0]))
        assertEquals("Q29: make it blue", q.reply(" make it blue\n"))
        assertEquals("bigger please", q.pictures.single().said)
        assertEquals("/home/user/a/index.html", q.page)
    }

    @Test
    fun aReplyTheLabelDoesNotTellIsSaid() {
        val q = parseBoard(
            """{"v":1,"questions":[{"id":"Q1","text":"Go?","own_words":"Q1:","options":[
                {"label":"Yes","send":"Q1: 1"},{"label":""},{"label":"No","send":"Q1: 2"},{"label":"No","send":"Q1: Nothing at all"},
                {"label":"Later","send":"Q1: Later, please"},{"label":"Never"},{"label":"Wait","send":"Q2: 7"}]},
              {"id":"Q2","text":"And?","own_words":"Q1: yes. Q2: "}, {"id":"Q3","text":"So?"}]}""",
        ).questions
        assertEquals(listOf(null, "Q1: 2", "Q1: Nothing at all", null, null, "Q2: 7"), q[0].options.map(q[0]::sends))
        assertEquals(listOf(null, "Q1: yes. Q2:", null), q.map { it.sendsBefore })
    }

    @Test
    fun everythingButTheIdAndTheTextMayBeMissing() {
        val q = parseBoard("""{"v":1,"questions":[{"id":"Q1","text":"Go?"},{"id":"Q2","text":"And?","detail":null,"options":null,"options2":3}]}""").questions
        assertEquals(listOf("Q1", "Q2"), q.map { it.id })
        assertTrue(q.all { it.open && it.prepared && it.options.isEmpty() && it.from == null && it.at == null })
        // Without the reply's own words, the id still says which question it answers.
        assertEquals("Q1: yes", q[0].reply("yes"))
        assertEquals(emptyList(), parseBoard("""{"v":1}""").questions)
    }

    @Test
    fun oneBadQuestionDoesNotSpoilTheOthers() {
        val b = parseBoard("""{"v":1,"questions":[7,{"text":"no id"},{"id":"Q3"},{"id":"Q4","text":"Good?","options":[{"send":"x"},{"label":"Yes"}]},{"id":"Q4","text":"twice"}]}""")
        val q = b.questions.single()
        assertEquals("Good?", q.text)
        assertEquals("Q4: Yes", q.reply(q.options.single()), "an option without its reply is answered by its label")
    }

    @Test
    fun aQuestionOfAnUnknownStateIsNeitherOpenNorKept() {
        val b = parseBoard("""{"v":1,"questions":[{"id":"Q1","text":"a","state":"kept","answer":"Yes"},{"id":"Q2","text":"b","state":"settled"}]}""")
        assertTrue(b.questions[0].kept && !b.questions[0].open)
        assertTrue(!b.questions[1].kept && !b.questions[1].open)
        assertEquals("Yes", b.questions[0].answer)
    }

    @Test
    fun saysWhyItCannotBeRead() {
        assertTrue(assertFailsWith<BoardUnreadable> { parseBoard("""{"v":2,"questions":[]}""") }.message!!.contains("newer app"))
        assertFailsWith<BoardUnreadable> { parseBoard("half a fi") }
        assertFailsWith<BoardUnreadable> { parseBoard("[]") }
    }

    @Test
    fun theRowCarriesTheBoard() {
        fun row(json: String) = FleetJson.decodeFromString(FleetSession.serializer(), json)
        val s = row("""{"session_id":"s1","board":{"title":"shop","waiting":7,"version":12,"path":"/home/user/b.json"}}""")
        assertEquals(BoardInfo("shop", 7, "12", "/home/user/b.json"), boardOf(s))
        assertEquals("7 questions for you", boardLine(s))
        assertEquals("abc", row("""{"board":{"version":"abc","path":"/b"}}""").board?.version)
        assertEquals("1 question for you", boardLine(row("""{"board":{"waiting":1,"version":null,"path":"/b"}}""")))
        // Nothing waits, no file to fetch, or no board: the row is as it was.
        assertNull(boardLine(row("""{"board":{"waiting":0,"path":"/b"}}""")))
        assertNull(boardOf(row("""{"board":{"waiting":3}}""")))
        assertNull(boardOf(row("""{"session_id":"s1"}""")))
        // Through the device's copy of the snapshot and back.
        assertEquals(s, row(FleetJson.encodeToString(FleetSession.serializer(), s)))
    }

    @Test
    fun theBadgeCountsASessionOnce() {
        val board = BoardInfo("shop", 7, "1", "/b")
        val working = FleetSession(sessionId = "a", state = SessionState.Working)
        val blocked = FleetSession(sessionId = "b", state = SessionState.Blocked)
        fun n(vararg s: FleetSession) = waitingSessions(Snapshot(sessions = s.toList()))
        assertEquals(0, n(working))
        assertEquals(1, n(working.copy(board = board)))
        assertEquals(1, n(blocked.copy(board = board)))
        assertEquals(2, n(blocked, working.copy(board = board)))
        assertEquals(0, n(working.copy(board = board.copy(waiting = 0))))
        assertEquals(0, n(working.copy(board = board, automated = Automated())))
    }

    @Test
    fun ticketLinesAreTickets() {
        val detail = """
            **What you get:** the cart keeps its items.

            - #763 The cart forgets a coupon (medium)
            - [#910](https://example.com/910): Two taps add an item twice · small

            * **SHOP-12** — The total is `0` for a moment
            - a plain point
        """.trimIndent()
        assertEquals(
            listOf(
                DetailPart.Markdown("**What you get:** the cart keeps its items."),
                DetailPart.Tickets(
                    listOf(
                        Ticket("#763", null, "The cart forgets a coupon", "medium"),
                        Ticket("#910", "https://example.com/910", "Two taps add an item twice", "small"),
                        Ticket("SHOP-12", null, "The total is `0` for a moment", null),
                    ),
                ),
                DetailPart.Markdown("- a plain point"),
            ),
            detailParts(detail),
        )
        // Code is code.
        assertEquals(1, detailParts("```\n- #1 not a ticket\n```").filterIsInstance<DetailPart.Markdown>().size)
        assertEquals(emptyList(), detailParts(""))
    }

    @Test
    fun theTagSaysWhatThereIsToLookAt() {
        fun q(detail: String = "", pictures: Int = 0) = BoardQuestion("Q", "t", detail = detail, pictures = List(pictures) { dev.pooltime.core.board.BoardPicture("/p$it.png") })
        assertNull(boardTag(q()))
        assertNull(boardTag(q("- one\n- two\n- three")))
        assertEquals("1 picture", boardTag(q(pictures = 1)))
        assertEquals("10 pictures", boardTag(q("- #1 a\n- #2 b", pictures = 10)))
        assertEquals("2 tickets", boardTag(q("- #1 a\n- #2 b")))
    }

    @Test
    fun saysOnlyWhatIsKnownOfAnAnswer() {
        val q = BoardQuestion("Q1", "Go?", from = dev.pooltime.core.board.Asker("Shop: cards"))
        fun way(step: AnswerStep, at: Long, label: String = "Yes") =
            standLine(BoardItem("Q1", "Go?", Stand.OnItsWay, q, BoardAnswer("Q1", "Go?", null, "Q1: 1", label, step = step, at = at)), "shop", 1_000) { 0 }
        assertEquals("“Yes” goes to shop in 5 s", way(AnswerStep.Holding, 6_000))
        assertEquals("“Yes” goes to shop in 1 s", way(AnswerStep.Holding, 1_000))
        assertEquals("“Yes” is on its way to shop", way(AnswerStep.Sending, 0))
        assertEquals("“Yes” is on its way to shop since 00:00", way(AnswerStep.Sent, 0))
        assertEquals("“first line…” is on its way to shop", way(AnswerStep.Sending, 0, "first line\nsecond"))
        fun asks(a: BoardAnswer?, of: BoardQuestion = q) = standLine(BoardItem("Q1", "Go?", Stand.Asks, of, a), "shop", 0)
        val a = BoardAnswer("Q1", "Go?", null, "Q1: 1", "Yes")
        assertEquals("Not sent: mini-1 is offline", asks(a.copy(step = AnswerStep.Failed, why = "mini-1 is offline")))
        assertEquals("The connection dropped while “Yes” was sent. It may have arrived.", asks(a.copy(step = AnswerStep.Unsure)))
        assertNull(asks(null))
        assertEquals("Asked by Shop: cards itself, not prepared by shop", asks(null, q.copy(prepared = false)))
        assertEquals("“Yes” is kept: Shop: cards doesn't have it yet", standLine(BoardItem("Q1", "Go?", Stand.Kept, q.copy(state = "kept", answer = "Yes")), "shop", 0))
        assertTrue(!slow(a.copy(step = AnswerStep.Sent, at = 0), 119_000) && slow(a.copy(step = AnswerStep.Sent, at = 0), 120_000))
    }
}
