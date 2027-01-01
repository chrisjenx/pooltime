package dev.pooltime.core

import dev.pooltime.core.fixtures.Fixtures
import dev.pooltime.core.lists.ListUnreadable
import dev.pooltime.core.lists.Place
import dev.pooltime.core.lists.Running
import dev.pooltime.core.lists.parseHeads
import dev.pooltime.core.lists.parseList
import kotlinx.serialization.json.jsonPrimitive
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertTrue

/** An assistant's list as the server sends it (`list.json` is written from its own types). */
class OwnerListTest {
    private val list = parseList(Fixtures.listJson)

    @Test
    fun whatWasAskedForAndHowFarItIs() {
        assertEquals("shop", list.title)
        assertEquals(Running.On, list.running)
        assertEquals("a1", list.assistant)
        // What stands still first, then by the project's stages; a part stands with its request.
        assertEquals(
            listOf(
                Triple("Search by colour", "building", "its session ended"),
                Triple("Coupons can be combined", "building", "1 of 1 parts done"),
                Triple("Address step", "in review", "2nd review, one remark left"),
            ),
            list.inWork.map { Triple(it.title, it.stage, it.line) },
        )
        assertEquals(listOf("Empty cart"), list.at(Place.Waits).map { it.title })
        assertEquals(listOf("Gift wrapping"), list.at(Place.NotStarted).map { it.title })
        assertEquals(listOf("Postcode check" to "it is out"), list.at(Place.Done).map { it.title to it.line })
        assertEquals(listOf("One of its parts"), list.parts("R2").map { it.title })
        assertEquals("s1", list.wanted.first { it.id == "R1" }.who.single().session)
    }

    @Test
    fun theQuestionsThatWaitOldestFirst() {
        assertEquals(listOf("Q2", "Q1"), list.questions.map { it.question.id })
        val (delete, cart) = list.questions
        assertTrue(delete.forGood && !cart.forGood)
        assertTrue("To run on mini-1:\n\n```\nshop orders\n```" in delete.question.detail, delete.question.detail)
        assertEquals(listOf(true, false), cart.question.options.map { it.pick })
        assertEquals(listOf(1, 2), cart.question.options.map { it.number })
        assertEquals("Shop: address", cart.question.from?.name)
        assertEquals(mapOf("/home/user/shop/1.png" to "s1"), cart.picturesOf)
        // An answer says what was shown with the server's own words for it, and nothing beside.
        assertEquals(setOf("text", "options", "pick", "why", "detail", "pictures", "request", "areas"), cart.shown.keys)
        assertEquals("You like it short.", cart.shown["why"]?.jsonPrimitive?.content)
    }

    @Test
    fun oneThingThatCannotBeReadHidesNothingElse() {
        val odd = parseList(
            """{"id":"l","rev":3,"project":"example/blog","about":{"running":"later"},"new":1,
                "requests":{"R1":{"title":"Kept","asked_at":5,"stage":{"name":"writing","group":"moving"}},"R2":7,"R10":{"title":"Last","asked_at":6},"R3":{"title":" "}},
                "questions":{"Q1":{"open":true},"Q2":{"open":true,"text":"Which?","options":[{"label":"A"},{"text":"no label"}]},"Q3":{"open":true,"text":"And this?"}}}""",
        )
        assertEquals("blog", odd.title)
        assertEquals(Running.SettingUp, odd.running)
        // From a server that doesn't say where it stands: its stage.
        assertEquals(listOf("Kept" to "writing", "Last" to ""), odd.wanted.map { it.title to it.stage })
        assertEquals(listOf("Q3"), odd.questions.map { it.question.id })
        assertEquals(2, odd.unread)
    }

    @Test
    fun aCommandKeepsToItsBlock() {
        val q = parseList("""{"id":"l","about":{},"questions":{"Q1":{"open":true,"text":"Run it?","run":{"text":"a ``` b","on":"mini-1"}}}}""").questions.single()
        assertTrue(q.question.detail.endsWith("````\na ``` b\n````"), q.question.detail)
    }

    @Test
    fun whatIsNoListSaysOnlyThat() {
        for (text in listOf("", "[]", "{}", """{"about":{"title":"my words"}}""", "my words")) {
            val e = assertFailsWith<ListUnreadable> { parseList(text) }
            assertEquals("the list is not readable", e.message)
        }
        assertEquals(listOf("a"), parseHeads("""{"lists":[{"id":"a","rev":4},{"rev":1},3]}""").map { it.id })
    }
}
