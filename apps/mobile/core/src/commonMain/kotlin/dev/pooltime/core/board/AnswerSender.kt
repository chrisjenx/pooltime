package dev.pooltime.core.board

import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.causes
import dev.pooltime.core.net.machineOffline
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.sessions.offlineMark
import kotlinx.coroutines.CancellationException

/** What came of sending an answer, as far as this device knows. */
sealed interface SendResult {
    /** It left for the session, which may be busy and not know it yet. */
    data object Gone : SendResult

    /** The connection dropped while it was sent, so it may have arrived. */
    data object Unsure : SendResult

    data class Refused(val why: String) : SendResult
}

/**
 * How an answer gets to its session: the one place a board sends from. Whether the session took it is
 * not this one's to say, only a newer board's.
 */
fun interface AnswerSender {
    suspend fun send(sessionId: String, text: String): SendResult
}

/** Sends an answer as a plain reply, once. */
class ReplySender(private val repo: SessionsRepository) : AnswerSender {
    override suspend fun send(sessionId: String, text: String): SendResult {
        offlineMark(repo.state.value.snapshot, sessionId)?.let { return SendResult.Refused("${it.machine} is offline") }
        return try {
            repo.reply(sessionId, text)
            SendResult.Gone
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            if (mayHaveArrived(e)) SendResult.Unsure else SendResult.Refused(e.message ?: "it was refused")
        }
    }

    private fun mayHaveArrived(e: Exception): Boolean = when (e) {
        is ApiError.Unreachable -> e.causes().none { c ->
            NEVER_CONNECTED.any { c::class.simpleName.orEmpty().contains(it) } || NEVER_CONNECTED_IOS.any { c.message.orEmpty().contains(it) }
        }
        is ApiError.Decode -> true
        // The server or a proxy gave up waiting for the machine.
        is ApiError.Server -> (e.status == 502 || e.status == 504) && !e.machineOffline()
        else -> false
    }

    private companion object {
        /** Network failures before anything could be sent, by class name (each platform has its own). */
        val NEVER_CONNECTED = listOf("ConnectTimeout", "ConnectException", "UnknownHost", "NoRouteToHost", "UnresolvedAddress")

        /** The same from NSURLSession: no internet, no such host, nobody listens. */
        val NEVER_CONNECTED_IOS = listOf("Code=-1009", "Code=-1003", "Code=-1004")
    }
}
