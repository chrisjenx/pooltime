package dev.pooltime.core.repo

import dev.pooltime.core.board.Boards
import dev.pooltime.core.lists.ListAnswers
import dev.pooltime.core.needs.NeedAnswers
import dev.pooltime.core.outbox.Outbox
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.flowOf
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

/** Lets the app run on for a moment after it was left, where the system would stop it at once (iOS). */
fun interface ExtraTime {
    /** Ask for it; call what this returns when it isn't needed any more. */
    fun ask(): () -> Unit
}

/**
 * The fleet's stream follows the app: there while it is open, and after it was left until what its
 * owner just sent has gone, which needs the stream ([Outbox]). That takes a moment, and never more
 * than [LINGER_MS]: what can't go by then is kept, goes when the app is opened again, and says so
 * there.
 *
 * On the main thread, as [Boards] and [Outbox].
 */
class Presence(
    private val sessions: SessionsRepository,
    private val outbox: Outbox,
    private val boards: Boards,
    private val scope: CoroutineScope,
    private val extra: ExtraTime? = null,
    private val lists: ListAnswers? = null,
    private val needs: NeedAnswers? = null,
) {
    private var leaving: Job? = null

    fun opened() {
        leaving?.cancel()
        leaving = null
        sessions.start()
    }

    /** The app is out of sight. [returning]: only to be shown again at once (a turned phone), so what can still be taken back stays. */
    fun left(returning: Boolean = false) {
        if (!returning) {
            boards.answers.sendNow()
            lists?.sendNow()
            needs?.sendNow()
        }
        leaving?.cancel()
        leaving = null
        fun going() = outbox.going() || lists?.going() == true || needs?.going() == true
        if (!going()) return sessions.stop()
        // Before anything else: the system may stop the app as soon as this returns.
        val done = extra?.ask() ?: {}
        leaving = scope.launch {
            withTimeoutOrNull(LINGER_MS) { combine(outbox.messages, sessions.state, lists?.state ?: flowOf(null), needs?.state ?: flowOf(null)) { _, _, _, _ -> going() }.first { !it } }
            sessions.stop()
        }.also { it.invokeOnCompletion { done() } }
    }

    companion object {
        /** Android freezes an app out of sight after 10 seconds. */
        const val LINGER_MS = 9_000L
    }
}
