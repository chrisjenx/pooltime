package dev.pooltime.core.sessions

import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.MachineLocation
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.proto.effectiveLocation

private const val NAME_WORDS = 5

/**
 * The repo picker's "No project" choice: a session in a new folder of its own. Also what `@home`
 * (or `@~`) in a prompt means.
 */
const val NO_PROJECT = "@home"

/** Whether an online machine [machine] names (all of them for null) can start a session with no project. */
fun canStartWithoutProject(snap: Snapshot, machine: String?): Boolean =
    snap.machines.any { it.online && it.matchesTarget(machine) && Capability.HOME_FOLDER in it.capabilities }

/** Why a session with no project cannot start on [machine] (null: it can). */
fun noProjectError(snap: Snapshot, machine: String?): String? = when {
    ServerCapability.HOME_FOLDER !in snap.serverCapabilities -> "the fleet server is too old for no-project sessions (update its pooltime)"
    canStartWithoutProject(snap, machine) -> null
    machine != null && targetLocation(machine) == null -> "$machine can't start a session without a project (update its pooltime)"
    else -> "no online machine can start a session without a project"
}

/** A request's `machine` that names a location rather than a machine: `@remote` or `@local`. */
fun locationTarget(location: String): String = "@$location"

/** The location a request's [machine] names (`@remote` / `@local`, any case); null for a machine name. */
fun targetLocation(machine: String?): String? {
    if (machine == null || !machine.startsWith('@')) return null
    return MachineLocation.ALL.firstOrNull { it.equals(machine.substring(1), ignoreCase = true) }
}

/** Whether [m] is what a request's [machine] names: all of them for null, those at a location, or one by name. */
fun MachineInfo.matchesTarget(machine: String?): Boolean =
    machine == null || targetLocation(machine)?.let { effectiveLocation == it } ?: (name == machine)

/**
 * The `@remote` / `@local` choices to offer: a location only when the online machines are at
 * both, so there is a choice to make.
 */
fun locationChoices(snap: Snapshot): List<String> {
    val online = snap.machines.filter { it.online }
    return MachineLocation.ALL.filter { l -> online.count { it.effectiveLocation == l }.let { it > 0 && it < online.size } }
}

/**
 * The location sessions that name no machine start at (`remote` or `local`), or null for any machine.
 * As on the server, only in a fleet with machines at both, offline ones too.
 */
fun defaultLocation(snap: Snapshot): String? =
    snap.startOn?.takeIf { on -> on in MachineLocation.ALL && MachineLocation.ALL.all { l -> snap.machines.any { it.effectiveLocation == l } } }

/** What `@words` can name: machines, locations, and repos by folder name or GitHub project. */
class Targets private constructor(
    val machines: List<String>,
    /** The locations some machine is tagged with (an untagged one is not counted). */
    private val tags: Set<String>,
    /** (what the user types, what placement goes by: the project when there is one). */
    private val repos: List<Pair<String, String>>,
) {
    /** `repo`, `owner/repo` or either followed by `/sub/folder`: the longest leading repo wins. */
    fun repo(word: String): Pair<String, String?>? {
        val w = word.trimEnd('/')
        var end: Int? = w.length
        while (end != null) {
            val head = w.substring(0, end)
            val hit = repos.firstOrNull { it.first.equals(head, ignoreCase = true) }
            if (hit != null) {
                val sub = w.substring(end).trim('/')
                return hit.second to sub.ifEmpty { null }
            }
            end = head.lastIndexOf('/').takeIf { it >= 0 }
        }
        return null
    }

    /** Whether `@word` names a machine or repo (so `@home` is that one, not a folder of its own). */
    internal fun names(word: String): Boolean = machine(word) != null || repo(word) != null

    /** What `@word` means as a machine: `@remote` / `@local` (a location), else a machine's name. */
    internal fun machine(word: String): String? {
        val named = machines.firstOrNull { it.equals(word, ignoreCase = true) }
        val location = MachineLocation.ALL.firstOrNull { it.equals(word, ignoreCase = true) }
        return when {
            // A machine named `remote` wins only while no machine is tagged with the location.
            location != null && (named == null || location in tags) -> locationTarget(location)
            else -> named
        }
    }

    companion object {
        fun of(snap: Snapshot): Targets {
            val repos = mutableListOf<Pair<String, String>>()
            for (r in snap.machines.filter { it.online }.flatMap { it.repos }) {
                val target = r.project ?: r.name
                repos += r.name to target
                r.project?.let { p ->
                    repos += p to target
                    if ('/' in p) repos += p.substringAfter('/') to target
                }
            }
            return Targets(snap.machines.map { it.name }, snap.machines.filter { it.location != null }.map { it.effectiveLocation }.toSet(), repos)
        }
    }
}

/**
 * A new-session request: `@machine` (or `@remote` / `@local`), `@repo[/sub]` and `@home` (or `@~`)
 * pulled out of the prompt.
 */
data class NewSessionRequest(
    /** A machine's name, or `@remote` / `@local` for the server to pick a machine there. */
    val machine: String? = null,
    val repo: String? = null,
    val subdir: String? = null,
    val prompt: String = "",
    /** No project: a new folder of the session's own. [repo] and [subdir] are then ignored. */
    val folder: Boolean = false,
) {
    /** The session name: the first few words of the prompt, `[Image #n]` tags skipped. */
    fun name(): String {
        val words = prompt.split(Regex("\\s+")).filter { it.isNotEmpty() }
        val kept = mutableListOf<String>()
        var i = 0
        while (i < words.size) {
            if (words[i] == "[Image" && words.getOrNull(i + 1)?.let(::isImageNumber) == true) {
                i += 2
                continue
            }
            kept += words[i]
            i++
        }
        return kept.take(NAME_WORDS).joinToString(" ")
    }

    companion object {
        fun parse(text: String, t: Targets): NewSessionRequest {
            var machine: String? = null
            var repo: String? = null
            var subdir: String? = null
            var folder = false
            val taken = mutableListOf<IntRange>()
            for (word in Regex("\\S+").findAll(text)) {
                val tok = word.value
                if (tok.startsWith('@')) {
                    val w = tok.substring(1)
                    if (machine == null) {
                        val m = t.machine(w)
                        if (m != null) {
                            machine = m
                            taken += word.range
                            continue
                        }
                    }
                    if (repo == null) {
                        val r = t.repo(w)
                        if (r != null) {
                            repo = r.first
                            subdir = r.second
                            taken += word.range
                            continue
                        }
                    }
                    // A machine or repo named `home` wins, as one named `remote` does over the location.
                    if (!folder && (w == "~" || (w.equals("home", ignoreCase = true) && !t.names(w)))) {
                        folder = true
                        taken += word.range
                    }
                }
            }
            return NewSessionRequest(machine, repo, subdir, without(text, taken), folder)
        }

        /** [text] without the words at [taken], each with the gap before it (after it at a line's start) or the line it had to itself; the rest as written. */
        private fun without(text: String, taken: List<IntRange>): String {
            val out = StringBuilder(text)
            for (r in taken.asReversed()) {
                var from = r.first
                var to = r.last + 1
                while (from > 0 && out[from - 1].isGap()) from--
                if (from == 0 || out[from - 1] == '\n') {
                    while (to < out.length && out[to].isGap()) to++
                    if (to < out.length && out[to] == '\n') to++
                }
                out.deleteRange(from, to)
            }
            return out.toString().trim()
        }

        private fun Char.isGap() = isWhitespace() && this != '\n'
    }
}

private fun isImageNumber(w: String): Boolean {
    if (!w.startsWith('#') || !w.endsWith(']')) return false
    val n = w.substring(1, w.length - 1)
    return n.isNotEmpty() && n.all { it.isDigit() }
}

/** A repo choice in the new-session picker: what to send as `repo` and how to show it. */
data class RepoChoice(val target: String, val label: String, val machines: List<String>)

/** Repos the online machines (all, or one) offer, one entry per project/name, sorted by label. */
fun repoChoices(snap: Snapshot, machine: String? = null): List<RepoChoice> {
    val by = LinkedHashMap<String, MutableList<String>>()
    val labels = HashMap<String, String>()
    for (m in snap.machines.filter { it.online && it.matchesTarget(machine) }) {
        for (r in m.repos) {
            val target = r.project ?: r.name
            labels.getOrPut(target) { r.project ?: r.name }
            val list = by.getOrPut(target) { mutableListOf() }
            if (m.name !in list) list += m.name
        }
    }
    return by.map { (t, ms) -> RepoChoice(t, labels[t] ?: t, ms) }.sortedBy { it.label.lowercase() }
}

/**
 * The repo (and folder) a request goes to: the one named, else the only one there is. A request
 * with no project goes to none (`""`).
 */
fun pickRepo(req: NewSessionRequest, snap: Snapshot): Result<Pair<String, String?>> {
    if (req.folder) return Result.success("" to null)
    req.repo?.let { return Result.success(it to req.subdir) }
    val names = snap.machines.filter { it.online && it.matchesTarget(req.machine) }
        .flatMap { m -> m.repos.map { it.name } }.distinct().sorted()
    return when (names.size) {
        1 -> Result.success(names[0] to null)
        0 -> Result.failure(IllegalStateException("no machine reports a repo to start a session in"))
        else -> Result.failure(IllegalStateException("pick a repo (or $NO_PROJECT for a new folder): ${names.joinToString(", ")}"))
    }
}
