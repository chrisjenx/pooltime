package dev.pooltime.core.sessions

import dev.pooltime.core.proto.FleetSession
import kotlin.concurrent.Volatile

/** How long an open session may be missing from the fleet before it counts as gone. */
const val FOLLOW_GRACE_MS = 5_000L

/**
 * The open session in [sessions]: by [id], else the session [last] (how it was last seen) turned
 * into under another id. An older agent reports a resumed background session under a new id once
 * a reply wakes it. That is the same job on the same machine and profile, or, when the server
 * sends no job id, the only session on that machine with its name. Only a session new since the
 * previous snapshot ([previous], its ids) is taken: one that was listed already is another
 * session, and following it would send replies, stops and removals there.
 */
fun followSession(
    sessions: List<FleetSession>,
    id: String,
    last: FleetSession?,
    previous: Set<String> = emptySet(),
): FleetSession? {
    sessions.firstOrNull { it.sessionId == id }?.let { return it }
    last ?: return null
    val here = sessions.filter { it.machine == last.machine && it.profile == last.profile && it.sessionId !in previous }
    return if (last.jobId.isNotEmpty()) {
        here.firstOrNull { it.jobId == last.jobId }
    } else {
        here.filter { it.jobId.isEmpty() && last.name.isNotEmpty() && it.name == last.name }.singleOrNull()
    }
}

/**
 * Keeps track of one open session across snapshots: follows it to a new id ([followSession]) and
 * says it is gone only once it has been missing for [graceMs], since the new id can show up a
 * snapshot later.
 */
class SessionFollower(openId: String, private val graceMs: Long = FOLLOW_GRACE_MS) {
    /** The id the session has now: the one it was opened with, or the one it was followed to. */
    @Volatile
    var id: String = openId
        private set

    /** The session as last found. */
    @Volatile
    var last: FleetSession? = null
        private set
    private var missingSince: Long? = null

    /** The ids of the snapshot [find] saw before the current one. */
    @Volatile
    private var previous: Set<String> = emptySet()
    private var current: Set<String> = emptySet()

    data class Found(
        val session: FleetSession?,
        /** Missing for longer than the grace. */
        val gone: Boolean,
        /** Missing, not gone yet: look again after this many milliseconds. */
        val recheckInMs: Long? = null,
    )

    /** Find the session in [sessions] (null: no snapshot yet), at time [now] (ms). */
    fun find(sessions: List<FleetSession>?, now: Long): Found {
        if (sessions == null) return Found(null, gone = false)
        val ids = sessions.mapTo(HashSet()) { it.sessionId }
        // The same snapshot again (another input changed): the one before it stays "previous".
        if (ids != current) {
            previous = current
            current = ids
        }
        val s = followSession(sessions, id, last, previous)
        if (s != null) {
            id = s.sessionId
            last = s
            missingSince = null
            return Found(s, gone = false)
        }
        val since = missingSince ?: now.also { missingSince = it }
        val left = graceMs - (now - since)
        return if (left > 0) Found(null, gone = false, recheckInMs = left) else Found(null, gone = true)
    }

    /** [find] without changing anything: for readers on other threads. */
    fun peek(sessions: List<FleetSession>?): FleetSession? = sessions?.let { followSession(it, id, last, previous) }
}
