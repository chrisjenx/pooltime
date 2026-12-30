package dev.pooltime.core.board

import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.transcript.resolveFilePath

/** A file to open: on [machine], as one that [session] names. */
data class FileAt(val machine: String, val path: String, val session: String)

/**
 * The file that [ref] names in a question on the board of [keeper], which [asker] asks (null: not
 * known, or no longer in the fleet). It is on the asker's machine, but for one in the keeper's own
 * folder that isn't in the asker's: the keeper may have written the question. Null for a relative
 * one without a folder to resolve it against.
 */
fun questionFile(ref: String, keeper: FleetSession, asker: FleetSession?): FileAt? {
    fun of(s: FleetSession) = resolveFilePath(ref, s.cwd.ifEmpty { s.projectDir })?.let { FileAt(s.machine, it, s.sessionId) }
    if (asker == null || !ref.startsWith("/")) return of(asker ?: keeper)
    val path = resolveFilePath(ref, null) ?: return null
    fun within(s: FleetSession) = listOf(s.cwd, s.projectDir).filter { it.trimEnd('/').isNotEmpty() && path.startsWith(it.trimEnd('/') + "/") }.maxOfOrNull { it.trimEnd('/').length } ?: 0
    // The asker's work tree often lies in the folder the keeper runs in.
    return of(if (within(keeper) > within(asker)) keeper else asker)
}
