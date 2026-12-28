package dev.pooltime.core

import dev.pooltime.core.nav.NavState
import dev.pooltime.core.nav.Route
import dev.pooltime.core.nav.Tab
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull

class NavStateTest {
    private val start = NavState()

    @Test
    fun starts_on_the_sessions_list_and_back_there_exits() {
        assertEquals(listOf<Route>(Route.Sessions), start.visible)
        assertNull(start.back())
    }

    @Test
    fun opening_a_session_pushes_it_and_back_returns_to_the_list() {
        val s = start.navigate(Route.Session("a"))
        assertEquals(listOf(Route.Sessions, Route.Session("a")), s.visible)
        assertEquals(listOf<Route>(Route.Sessions), s.back()!!.visible)
    }

    @Test
    fun opening_another_detail_replaces_the_open_one_instead_of_stacking() {
        val s = start.navigate(Route.Session("a")).navigate(Route.File("mini-1", "/tmp/a.png")).navigate(Route.Session("b"))
        assertEquals(listOf(Route.Sessions, Route.Session("b")), s.visible)
    }

    @Test
    fun a_file_stacks_on_its_session() {
        val s = start.navigate(Route.Session("a")).navigate(Route.File("mini-1", "/tmp/a.png"))
        assertEquals(listOf(Route.Sessions, Route.Session("a"), Route.File("mini-1", "/tmp/a.png")), s.visible)
    }

    @Test
    fun each_tab_keeps_its_own_stack() {
        val s = start.navigate(Route.Session("a"))
            .select(Tab.Chat).navigate(Route.Chat("c1"))
            .select(Tab.Sessions)
        assertEquals(listOf(Route.Sessions, Route.Session("a")), s.visible)
        val chat = s.select(Tab.Chat)
        assertEquals(listOf(Route.Sessions, Route.Session("a"), Route.Chats, Route.Chat("c1")), chat.visible)
        assertEquals(Tab.Chat, chat.tab)
    }

    @Test
    fun back_pops_the_tab_then_returns_to_sessions_then_exits() {
        var s: NavState? = start.select(Tab.Chat).navigate(Route.Chat("c1"))
        s = s!!.back()
        assertEquals(Tab.Chat, s!!.tab)
        assertEquals(listOf(Route.Sessions, Route.Chats), s.visible)
        s = s.back()
        assertEquals(Tab.Sessions, s!!.tab)
        assertEquals(listOf<Route>(Route.Sessions), s.visible)
        assertNull(s.back())
    }

    @Test
    fun reselecting_the_current_tab_pops_to_its_root() {
        val s = start.select(Tab.Chat).navigate(Route.Chat("c1")).select(Tab.Chat)
        assertEquals(listOf(Route.Sessions, Route.Chats), s.visible)
    }

    @Test
    fun a_session_link_opens_over_the_list_on_the_sessions_tab() {
        val s = start.select(Tab.Pool).openSession("abc-1")
        assertEquals(Tab.Sessions, s.tab)
        assertEquals(listOf(Route.Sessions, Route.Session("abc-1")), s.visible)
        assertEquals(listOf<Route>(Route.Sessions), s.back()!!.visible)
    }

    @Test
    fun navigating_to_a_tab_root_switches_tab() {
        val s = start.navigate(Route.Pool)
        assertEquals(Tab.Pool, s.tab)
        assertEquals(listOf(Route.Sessions, Route.Pool), s.visible)
    }

    @Test
    fun survives_a_round_trip_through_its_saved_form() {
        val s = start.navigate(Route.Session("a")).select(Tab.Chat).navigate(Route.Chat("c1"))
        assertEquals(s, NavState.restore(s.save()))
        assertEquals(NavState(), NavState.restore("not json"))
    }

    @Test
    fun a_file_keeps_the_session_it_was_opened_from_across_a_restore() {
        val s = start.navigate(Route.Session("a")).navigate(Route.File("m", "/x.html", "a"))
        assertEquals(s, NavState.restore(s.save()))
        // Saved by an older app (no session): it opens as before, without one.
        val old = start.navigate(Route.Session("a")).navigate(Route.File("m", "/x.html")).save()
        kotlin.test.assertFalse("session" in old)
        assertEquals(Route.File("m", "/x.html", ""), NavState.restore(old).visible.last())
    }

    @Test
    fun the_current_detail_is_what_a_list_highlights() {
        val s = start.navigate(Route.Session("a")).navigate(Route.File("m", "/x.txt"))
        assertEquals("a", s.openSessionId)
        assertEquals("c1", start.select(Tab.Chat).navigate(Route.Chat("c1")).openChatId)
    }

    @Test
    fun a_chat_opened_from_sessions_opens_in_the_chat_tab() {
        val n = NavState().navigate(Route.Chat("c1"))
        assertEquals(Tab.Chat, n.tab)
        assertEquals(listOf(Route.Sessions, Route.Chats, Route.Chat("c1")), n.visible)
        assertEquals(listOf(Route.Sessions), n.stack(Tab.Sessions))
        assertEquals(Tab.Sessions, n.back()!!.back()!!.tab)
    }

    @Test
    fun aSessionOpenedFromAnotherGoesBackToIt() {
        val from = NavState().openSession("shop")
        val to = from.openSessionFrom("cards")
        assertEquals(listOf(Route.Sessions, Route.Session("shop"), Route.Session("cards")), to.visible)
        assertEquals(from, to.back())
        // One already under it is gone back to, not piled up.
        assertEquals(from, to.openSessionFrom("shop"))
    }
}
