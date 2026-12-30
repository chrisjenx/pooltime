package dev.pooltime.core.board

import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.transcript.resolveFilePath

/** A file to open: on [machine], as one that [session] names. */
data class FileAt(val machine: String, val path: String, val session: String)

/** The work tree in a repo's `.claude/worktrees` that a path is in. */
private val WORK_TREE = Regex("""^.*?/\.claude/worktrees/[^/]+""")

/** The folders [s] works in: its work tree alone when it has one, or it would have all of the repo. */
private fun folders(s: FleetSession): List<String> =
    WORK_TREE.find(s.cwd)?.let { listOf(it.value) } ?: listOf(s.cwd, s.projectDir).map { it.trimEnd('/') }.filter { it.isNotEmpty() }

/** How long the longest of [folders] is that [path] lies in; 0 for none. */
private fun within(path: String, folders: List<String>): Int = folders.filter { path.startsWith("$it/") }.maxOfOrNull { it.length } ?: 0

/**
 * The file that [ref] names in a question on the board of [keeper], which [asker] asks (null: not
 * known, or no longer in the fleet). It is on the asker's machine, but for one beside the board or
 * in the keeper's own folder and not in the asker's: the keeper may have written the question. Null
 * for a relative one without a folder to resolve it against.
 */
fun questionFile(ref: String, keeper: FleetSession, asker: FleetSession?): FileAt? {
    fun of(s: FleetSession) = resolveFilePath(ref, s.cwd.ifEmpty { s.projectDir })?.let { FileAt(s.machine, it, s.sessionId) }
    if (asker == null || !ref.startsWith("/")) return of(asker ?: keeper)
    val path = resolveFilePath(ref, null) ?: return null
    // The asker's work tree often lies in the folder the keeper runs in: another work tree is not the keeper's.
    val keepers = folders(keeper) + listOfNotNull(keeper.board?.path?.substringBeforeLast('/', "")?.ifEmpty { null })
    val others = WORK_TREE.find(path)?.value?.let { it !in keepers } == true
    return of(if (!others && within(path, keepers) > within(path, folders(asker))) keeper else asker)
}
