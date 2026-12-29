package dev.pooltime.core.repo

import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.SessionNews
import dev.pooltime.core.util.nowMs
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/**
 * When the owner has seen a session's news ([FleetSession.news]) in the app: it was whole on screen,
 * in the app in front, and a touch came [READ_MS] or more later; or its session was opened. What it
 * finds goes to [SessionsRepository.seeNews].
 *
 * The screens say what they show from the main thread.
 */
class NewsReader(
    private val repo: SessionsRepository,
    private val scope: CoroutineScope,
    private val clock: () -> Long = ::nowMs,
) {
    private class Shown(val session: String, val at: Long, val since: Long)

    /** News whole on screen, by the place that shows it. */
    private val shown = HashMap<Any, Shown>()
    private var front = false

    private val _held = MutableStateFlow<Map<String, SessionNews>>(emptyMap())

    /** News seen by opening its session, which that screen shows until it was there long enough to read. */
    val held: StateFlow<Map<String, SessionNews>> = _held.asStateFlow()

    /** The sessions in the sections that are open on the list now, scrolled to or not: their news needs no banner. */
    var listed: Set<String> = emptySet()

    /** The app is in front ([on]), or not any more. What it shows appears anew then. */
    fun front(on: Boolean) {
        front = on
        val now = clock()
        for ((place, s) in shown.toMap()) shown[place] = Shown(s.session, s.at, now)
    }

    /** [place] shows all of the news [session] told at [at]. */
    fun shows(place: Any, session: String, at: Long) {
        val was = shown[place]
        if (was?.session != session || was.at != at) shown[place] = Shown(session, at, clock())
    }

    /** [place] shows none, or not all of it. */
    fun hides(place: Any) {
        shown.remove(place)
    }

    /** The owner touched the app. */
    fun touched() {
        if (!front) return
        val now = clock()
        for (s in shown.values.filter { now - it.since >= READ_MS }) saw(s.session, s.at)
    }

    /** The owner has read it: by a touch, or opened from its banner. */
    fun saw(session: String, at: Long) {
        _held.update { all -> if (all[session]?.let { it.at <= at } == true) all - session else all }
        repo.seeNews(session, at)
    }

    /**
     * The screen of [session] was opened: its news counts as seen, by the server's own list (a push may
     * have led here, ahead of it). Cancel it when the screen is left before that came.
     */
    fun opened(session: () -> String): Job = scope.launch {
        fun of(st: SessionsState): FleetSession? = st.snapshot?.let { it.sessions + it.offlineSessions }?.firstOrNull { it.sessionId == session() }
        val s = of(repo.state.first { it.link == Link.Live && of(it) != null }) ?: return@launch
        val news = s.news?.takeUnless { it.seen } ?: return@launch
        _held.update { it + (s.sessionId to news) }
        repo.seeNews(s.sessionId, news.at)
    }

    /** That screen is gone. */
    fun left(session: String) = _held.update { it - session }

    companion object {
        /** News must have been on screen this long before a touch counts, as in the terminal. */
        const val READ_MS = 5_000L
    }
}

/** What the screen of [s] says of its news: what was not seen, or was only just by opening it ([held]). */
fun openNews(s: FleetSession, held: Map<String, SessionNews>): SessionNews? {
    val news = s.news?.takeIf { s.automated == null && it.text.isNotBlank() } ?: return null
    return held[s.sessionId]?.takeIf { it.at == news.at } ?: news.takeUnless { it.seen }
}

private val space = Regex("\\s+")
private val marks = Regex("[*_`]")

private fun plain(text: String) = text.replace(marks, "").replace(space, " ").trim()

/** Whether [texts], in view in the conversation, say all of [news] (several are joined by ` · `). */
fun saysNews(texts: List<String>, news: String): Boolean {
    val said = texts.map(::plain)
    return plain(news).split(" · ").all { part -> said.any { part in it } }
}
