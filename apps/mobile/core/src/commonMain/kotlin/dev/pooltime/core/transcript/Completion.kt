package dev.pooltime.core.transcript

import dev.pooltime.core.generated.BUILTIN_COMMANDS_JSON
import dev.pooltime.core.proto.CommandInfo
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import kotlinx.serialization.Serializable

/** The `/` or `@` word being typed at the cursor. */
data class Trigger(val char: Char, val query: String, val start: Int, val end: Int)

enum class SuggestionKind { Command, Skill, Machine, Repo, File }

data class Suggestion(val insert: String, val label: String, val detail: String, val kind: SuggestionKind)

@Serializable
private data class BuiltinFile(val commands: List<CommandInfo> = emptyList())

/** Claude Code's built-in commands and skills (embedded from `src/fleet/view/cc_commands.json`). */
val builtinCommands: List<CommandInfo> by lazy {
    runCatching { FleetJson.decodeFromString(BuiltinFile.serializer(), BUILTIN_COMMANDS_JSON).commands }.getOrDefault(emptyList())
}

/**
 * The trigger under [cursor]: `/word` only at the very start (Claude Code runs commands only
 * there), `@word` after a space or at the start.
 */
fun triggerAt(text: String, cursor: Int): Trigger? {
    if (cursor < 0 || cursor > text.length) return null
    var start = cursor
    while (start > 0 && !text[start - 1].isWhitespace()) start--
    if (start == cursor) return null
    val c = text[start]
    var end = cursor
    while (end < text.length && !text[end].isWhitespace()) end++
    val query = text.substring(start + 1, cursor)
    return when {
        c == '/' && start == 0 -> Trigger('/', query, start, end)
        c == '@' -> Trigger('@', query, start, end)
        else -> null
    }
}

private fun <T> ranked(items: List<T>, query: String, limit: Int, key: (T) -> String): List<T> {
    val q = query.lowercase()
    val prefix = items.filter { key(it).lowercase().startsWith(q) }
    val inside = items.filter { it !in prefix && key(it).lowercase().contains(q) }
    return (prefix + inside).take(limit)
}

private fun under(dir: String, root: String): Boolean {
    val r = root.trimEnd('/')
    return r.isNotEmpty() && (dir == root || dir == r || dir.startsWith("$r/"))
}

/**
 * The machine repo [session] runs in: the deepest repo folder holding its project folder or
 * working folder, else the repo of the worktree it is in (worktrees can live outside the repo).
 */
fun sessionRepo(machine: MachineInfo, session: FleetSession): String? {
    val dirs = listOf(session.projectDir, session.cwd).filter { it.isNotEmpty() }
    for (dir in dirs) {
        machine.repos.filter { under(dir, it.path) }.maxByOrNull { it.path.length }?.let { return it.name }
    }
    for (dir in dirs) {
        machine.resources.worktrees.filter { under(dir, it.path) }.maxByOrNull { it.path.length }?.let { return it.repo }
    }
    return null
}

/**
 * The commands and skills Claude Code offers in [session]: its profile's (the machine's default
 * list when the agent predates profiles or the session names none), its repo's own first, and
 * none of other repos'.
 */
fun sessionCommands(machine: MachineInfo?, session: FleetSession?): List<CommandInfo> {
    if (machine == null) return emptyList()
    val profile = session?.profile?.let { id -> machine.profiles.firstOrNull { it.id == id } }
    val all = profile?.commands ?: machine.resources.commands
    val repo = session?.let { sessionRepo(machine, it) }
    val (own, shared) = all.filter { it.repo == null || it.repo == repo }.partition { it.repo != null }
    return own + shared
}

/**
 * `/` suggestions: the session's own commands and skills first, then the built-ins. All of them
 * by default, as Claude Code's own menu scrolls through every one.
 */
fun slashSuggestions(query: String, machineCommands: List<CommandInfo>, builtins: List<CommandInfo> = builtinCommands, limit: Int = Int.MAX_VALUE): List<Suggestion> {
    val seen = HashSet<String>()
    val all = (machineCommands + builtins).filter { it.name.isNotBlank() && seen.add(it.name) }
    return ranked(all, query, limit) { it.name }.map {
        Suggestion("/${it.name}", "/${it.name}", it.description, if (it.kind == "skill") SuggestionKind.Skill else SuggestionKind.Command)
    }
}

/** `@` suggestions: files in the session's folder, then machines and repos (as the terminal targets). */
fun mentionSuggestions(query: String, files: List<String>, machines: List<String>, repos: List<String>, limit: Int = 40): List<Suggestion> {
    val f = files.take(limit).map { Suggestion("@$it", it, "file", SuggestionKind.File) }
    val m = ranked(machines.distinct(), query, 10) { it }.map { Suggestion("@$it", it, "machine", SuggestionKind.Machine) }
    val r = ranked(repos.distinct(), query, 10) { it }.map { Suggestion("@$it", it, "repo", SuggestionKind.Repo) }
    return (f + m + r).take(limit)
}

/** [text] with the trigger's word replaced by [s] and a space; the new cursor position. */
fun apply(text: String, trigger: Trigger, s: Suggestion): Pair<String, Int> {
    val tail = text.substring(trigger.end)
    val sep = if (tail.startsWith(" ")) "" else " "
    val out = text.substring(0, trigger.start) + s.insert + sep + tail
    return out to trigger.start + s.insert.length + 1
}
