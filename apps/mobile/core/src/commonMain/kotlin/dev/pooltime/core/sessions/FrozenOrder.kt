package dev.pooltime.core.sessions

import dev.pooltime.core.proto.FleetSession

/**
 * The sections to show while the user may be about to tap a row. Thawed, that is [fresh]. Frozen
 * (a finger is on the list, it scrolls, or it just did), no row changes place: every row of [shown]
 * stays where it is, showing its session's latest data from [fresh] (a removed session stays, stale,
 * until the list thaws); sessions new to the list are appended to the end of their section, and new
 * sections after the shown ones, so nothing above the finger moves.
 */
fun freeze(shown: List<Section>, fresh: List<Section>, frozen: Boolean): List<Section> {
    if (!frozen || shown.isEmpty()) return fresh
    val latest = HashMap<String, FleetSession>()
    for (sec in fresh) for (s in sec.sessions) {
        latest[s.sessionId] = s
    }
    val placed = HashSet<String>()
    val out = shown.map { sec ->
        sec.copy(sessions = sec.sessions.map { s -> placed += s.sessionId; latest[s.sessionId] ?: s })
    }.toMutableList()
    for (sec in fresh) {
        val added = sec.sessions.filter { it.sessionId !in placed }
        if (added.isEmpty()) continue
        val i = out.indexOfFirst { it.key == sec.key }
        if (i >= 0) out[i] = out[i].copy(sessions = out[i].sessions + added) else out += sec.copy(sessions = added)
        added.forEach { placed += it.sessionId }
    }
    return out
}
