package dev.pooltime.core.nav

import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/** Every place in the app (a Navigation 3 key). Serializable so the back stacks survive process death. */
@Serializable
sealed interface Route {
    @Serializable data object Sessions : Route

    @Serializable data class Session(val id: String) : Route

    /**
     * A file on [machine], opened from [session]'s transcript (empty when not known): the agent also
     * opens what that session names. [over]: the session on screen, where that is another one.
     */
    @Serializable data class File(val machine: String, val path: String, val session: String = "", val over: String = "") : Route {
        /** The session it was opened over. */
        val from: String get() = over.ifEmpty { session }
    }

    /** [machine]'s [port] in the in-app browser, through port tunnels, opened from [session]. */
    @Serializable data class Browser(val machine: String, val session: String, val port: Int) : Route

    /** What all assistants ask, one question after the other. */
    @Serializable data object Answers : Route

    /** Setting up an assistant for [project]; empty: one is to be chosen. */
    @Serializable data class SetUp(val project: String = "", /** The Claude Code profile it is for; empty: the one that shows. */ val profile: String = "") : Route

    @Serializable data object NewSession : Route

    @Serializable data object Settings : Route

    /** Settings > Notifications. */
    @Serializable data object NotificationSettings : Route

    @Serializable data object Chats : Route

    @Serializable data class Chat(val id: String) : Route

    @Serializable data object Pool : Route
}

/** The bottom-bar (or rail) tabs, each with its own back stack starting at [root]. */
enum class Tab(val root: Route) {
    Sessions(Route.Sessions),
    Chat(Route.Chats),
    Pool(Route.Pool),
}

/**
 * The app's navigation as plain data: one back stack per tab and the tab shown. The screen shows
 * [visible]: the start tab's stack, then the current tab's (so back pops the current tab, then
 * returns to Sessions, and only the Sessions list exits the app). Immutable; every change returns a
 * new state, which is what the UI keeps (and saves) as its single source of truth.
 */
@Serializable
data class NavState(
    val tab: Tab = Tab.Sessions,
    val stacks: Map<Tab, List<Route>> = Tab.entries.associateWith { listOf(it.root) },
) {
    fun stack(t: Tab): List<Route> = stacks[t]?.takeIf { it.isNotEmpty() } ?: listOf(t.root)

    val visible: List<Route>
        get() = if (tab == START) stack(START) else stack(START) + stack(tab)

    /** The session open in the Sessions tab (for highlighting its row in a list beside it). */
    val openSessionId: String? get() = stack(Tab.Sessions).filterIsInstance<Route.Session>().lastOrNull()?.id
    val openChatId: String? get() = stack(Tab.Chat).filterIsInstance<Route.Chat>().lastOrNull()?.id

    /**
     * Go to [r]: a tab root switches to that tab; a session or chat replaces whatever detail is open
     * in its tab (tapping rows in a list beside a detail must not pile up history); anything else is
     * pushed on the current tab.
     */
    fun navigate(r: Route): NavState {
        Tab.entries.firstOrNull { it.root == r }?.let { return copy(tab = it) }
        // A session or chat opens in its own tab (a shortcut may open a chat from Sessions), over
        // that tab's list.
        val home = when (r) {
            is Route.Session -> Tab.Sessions
            is Route.Chat -> Tab.Chat
            else -> tab
        }
        val cur = stack(home)
        val next = when (r) {
            is Route.Session, is Route.Chat -> listOf(home.root, r)
            else -> if (cur.last() == r) cur else cur + r
        }
        return copy(tab = home, stacks = stacks + (home to next))
    }

    /** Go to session [id] from another one that names it: back returns there. */
    fun openSessionFrom(id: String): NavState {
        val r = Route.Session(id)
        val cur = stack(Tab.Sessions)
        // Already under this one: back to it.
        val at = cur.indexOf(r)
        return copy(tab = Tab.Sessions, stacks = stacks + (Tab.Sessions to if (at >= 0) cur.take(at + 1) else cur + r))
    }

    /** What [r] leads to, in its place. */
    fun replace(r: Route, by: Route): NavState = copy(stacks = stacks.mapValues { (_, s) -> if (by in s) s - r else s.map { if (it == r) by else it } })

    /** Tap on a tab: switch to it, or pop it to its root when it is already shown. */
    fun select(t: Tab): NavState =
        if (t == tab) copy(stacks = stacks + (t to listOf(t.root))) else copy(tab = t)

    /** One step back; null when the app should close (the Sessions list is the only thing shown). */
    fun back(): NavState? {
        val cur = stack(tab)
        return when {
            cur.size > 1 -> copy(stacks = stacks + (tab to cur.dropLast(1)))
            tab != START -> copy(tab = START)
            else -> null
        }
    }

    /** A `pooltime://session/<id>` link: the session over the list, as if tapped there. */
    fun openSession(id: String): NavState =
        copy(tab = Tab.Sessions, stacks = stacks + (Tab.Sessions to listOf(Route.Sessions, Route.Session(id))))

    fun save(): String = json.encodeToString(serializer(), this)

    companion object {
        val START = Tab.Sessions
        private val json = Json { ignoreUnknownKeys = true }

        /** A saved state, or the start when it cannot be read (an older app version's format). */
        fun restore(saved: String): NavState = runCatching { json.decodeFromString(serializer(), saved) }.getOrDefault(NavState())
    }
}
