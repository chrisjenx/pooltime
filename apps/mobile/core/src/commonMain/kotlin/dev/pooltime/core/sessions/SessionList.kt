package dev.pooltime.core.sessions

import dev.pooltime.core.lists.Assistant
import dev.pooltime.core.board.boardAsks
import dev.pooltime.core.board.boardLine
import dev.pooltime.core.proto.Activity
import dev.pooltime.core.proto.ActivityKind
import dev.pooltime.core.proto.FlagSource
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.NeedsYou
import dev.pooltime.core.proto.PrInfo
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.transcript.standsIn
import dev.pooltime.core.util.clockTime
import dev.pooltime.core.util.localOffsetMs

/**
 * What the session list shows: grouping, ordering, filters and ages. A port of
 * `src/fleet/view/model.rs` so the phone lists sessions exactly as `pooltime view` does.
 */
enum class Group(val title: String) {
    Pinned("Pinned"),
    NeedsInput("Needs input"),
    Working("Working"),
    /** Claude Code says working, but nothing runs or is scheduled. */
    Completed("Completed"),
    Idle("Idle"),
    /** Done for now, but a wake-up (cron, loop) brings it back: out of the way, below Completed. */
    Scheduled("Scheduled"),
    /** Tagged automated, whatever it is doing: apart from the owner's own sessions. */
    Automated("Automated"),
    /** On a machine that went offline ([Snapshot.offlineSessions]): last, in either view. */
    Offline("Offline"),
}

/** How the list is grouped: by state, or by the folder (project) a session was started in. */
enum class ViewMode { State, Folder }

/**
 * What the session is really doing, by the agent's reading; null from older agents (which are
 * grouped by state alone) or for a kind this build does not know.
 */
fun activityOf(s: FleetSession): ActivityKind? = s.activity?.kind?.takeIf { it != ActivityKind.Unknown }

/** Waiting for an answer, whoever is to give it: blocked, or working with status `waiting`. */
fun asks(s: FleetSession): Boolean =
    s.state == SessionState.Blocked || (s.state == SessionState.Working && s.status == SessionStatus.Waiting)

/**
 * Whether [now] asks something that [then], the same session before, did not: another dialog, or
 * another text where the ids can't tell (one is missing, or a stand-in has got its real id).
 */
fun asksAnew(now: FleetSession, then: FleetSession?): Boolean = when {
    !asks(now) -> false
    then == null || !asks(then) -> true
    now.dialog != null && then.dialog != null && standsIn(now.dialog) == standsIn(then.dialog) -> now.dialog != then.dialog
    // Only a dialog that isn't written yet says what it asks before it has an id.
    then.dialog != null && now.dialog == null && now.asked != null -> true
    // An id only goes from a stand-in to the real one, never back.
    standsIn(now.dialog) && then.dialog != null -> true
    else -> now.needs != then.needs
}

/**
 * Waiting for an answer from its owner (as the server's "needs input" push). One whose question
 * another session has on its board isn't ([FleetSession.with]): it is asked there.
 */
fun needsInput(s: FleetSession): Boolean = asks(s) && s.with == null

/**
 * What a row says of a session whose wait another one has: an arrow to it once it is on its list;
 * null without one. The name keeps [room] characters.
 */
fun withLine(s: FleetSession, room: Int = Int.MAX_VALUE): String? = s.with?.let {
    val name = cut(oneLine(it.name).ifEmpty { "another session" }, room)
    if (it.pending) "$name first" else "→ $name"
}

/** The same for a screen reader, which has no word for the arrow. */
fun withSpoken(s: FleetSession): String? = withLine(s)?.replaceFirst("→ ", "asked by ")

/** [text] in [room] characters, with an ellipsis where it is cut and never half an emoji. */
internal fun cut(text: String, room: Int): String {
    if (text.length <= room) return text
    val n = room - 1
    return text.take(if (n > 0 && text[n - 1].isHighSurrogate()) n - 1 else n).trimEnd() + "…"
}

/** The name of the session that has the question keeps this many characters on a row, or the end of the row is cut. */
private const val NAME_LEAST = 24

/**
 * [s] by what it does, where it waits for its owner only by Claude Code's reading of its text while
 * it keeps a live board ([FleetSession.guessed], the server's to say): what it asks stands there, so
 * that reading says nothing. Any other session as it is.
 */
fun byItsBoard(s: FleetSession): FleetSession {
    if (!s.guessed || s.state != SessionState.Blocked) return s
    // Where nobody says what it does, its turn is over.
    val activity = if (activityOf(s) == null) Activity(ActivityKind.Idle) else s.activity
    return s.copy(state = SessionState.Working, needs = null, waitingFor = null, guess = s.needs, activity = activity)
}

/** How Claude Code puts an open dialog in what a session needs; the question and its options follow. */
private const val DIALOG = "answer:"

/** What [s] asks, as another session's list has it where that is where it is asked. */
fun question(s: FleetSession): String? =
    if (asks(s) && s.with != null) s.needs?.let { it.trimStart().removePrefix(DIALOG).trimStart() } else s.needs

/** Waiting for its owner: for an answer, or with a flag up ([FleetSession.needsYou]), which it may have while it works. */
fun needsOwner(s: FleetSession): Boolean = needsInput(s) || s.needsYou != null

/**
 * Whether the session has nothing else to do until its owner does what its flag says (as the
 * server's `flag_blocks`, for reminders). A shell's flag says so itself; with the agent's, the
 * session may also just have come to rest.
 */
fun flagBlocks(s: FleetSession): Boolean {
    val flag = s.needsYou ?: return false
    if (flag.blocked || flag.source == FlagSource.Shell) return flag.blocked
    return when (activityOf(s)) {
        ActivityKind.Idle, ActivityKind.Scheduled -> true
        ActivityKind.Active, ActivityKind.Background, ActivityKind.Stalled -> false
        else -> s.state == SessionState.Done || s.state == SessionState.Stopped || s.state == SessionState.Failed
    }
}

/** It has a flag up and goes on with other work meanwhile. One at a question doesn't. */
fun stillWorking(s: FleetSession): Boolean = s.needsYou != null && !asks(s) && !flagBlocks(s)

/** Whether [a] and [b] are one flag, which may have come to block its session meanwhile. */
fun sameFlag(a: NeedsYou, b: NeedsYou): Boolean = a.copy(blocked = false, ended = false) == b.copy(blocked = false, ended = false)

/**
 * Its turn ended (Claude Code says `done`) but work it started (subagents, background shells, MCP
 * tasks) is still running: that is working.
 */
fun doneButWorking(s: FleetSession): Boolean =
    s.state == SessionState.Done && activityOf(s) == ActivityKind.Background

/** The group a session's flag, the questions on its board, its state and activity put it in, pins aside. */
fun stateGroup(s: FleetSession): Group = if (needsOwner(s) || boardAsks(s) > 0) Group.NeedsInput else workGroup(s)

/** The same with its flag and board aside: how its own work stands. */
fun workGroup(s: FleetSession): Group {
    if (needsInput(s)) return Group.NeedsInput
    // Another session has its question: nothing runs until that is answered.
    if (asks(s)) return Group.Idle
    val activity = activityOf(s)
    return when (s.state) {
        SessionState.Blocked -> Group.NeedsInput
        SessionState.Done -> when {
            doneButWorking(s) -> Group.Working
            activity == ActivityKind.Scheduled -> Group.Scheduled
            else -> Group.Completed
        }
        SessionState.Failed, SessionState.Stopped -> Group.Completed
        SessionState.Working, SessionState.Unknown -> when (activity) {
            ActivityKind.Idle -> Group.Idle
            ActivityKind.Scheduled -> Group.Scheduled
            else -> Group.Working
        }
    }
}

/** Why a session is not simply working (`waiting on 2 subagents`, `idle`); null while it runs a turn. */
fun activityLabel(s: FleetSession): String? {
    val kind = activityOf(s) ?: return null
    if (kind == ActivityKind.Active) return null
    val label = s.activity?.label?.trim()?.takeIf { it.isNotEmpty() }
    return label ?: when (kind) {
        ActivityKind.Idle -> "idle"
        ActivityKind.Scheduled -> "next wake-up scheduled"
        else -> null
    }
}

/**
 * The group a session is listed in: pinned ones first whatever their state, and automated ones
 * together, even while they wait for an answer (it comes from elsewhere).
 */
fun groupOf(s: FleetSession): Group = when {
    s.pinned -> Group.Pinned
    s.automated != null -> Group.Automated
    else -> stateGroup(s)
}

/** How many of [rows] are in each state (`2 waiting · 5 working`), for the Automated group's header. */
fun inside(rows: List<FleetSession>): String {
    val by = rows.groupingBy { stateGroup(it) }.eachCount()
    return listOf(
        Group.NeedsInput to "waiting",
        Group.Working to "working",
        Group.Completed to "completed",
        Group.Idle to "idle",
        Group.Scheduled to "scheduled",
    ).mapNotNull { (g, what) -> by[g]?.let { "$it $what" } }.joinToString(" · ")
}

data class Counts(
    val blocked: Int = 0,
    val working: Int = 0,
    val completed: Int = 0,
    val idle: Int = 0,
    val scheduled: Int = 0,
    /** Listed under Automated, and in none of the others. */
    val automated: Int = 0,
    /** Sessions with news their owner has not seen, whatever else they are counted as. */
    val news: Int = 0,
)

/** [assistants] count as waiting for what is on their lists; where one's session isn't there, for that alone. */
fun counts(snap: Snapshot, assistants: List<Assistant> = emptyList()): Counts {
    val at = assistants.associateBy { it.id }
    var b = 0
    var w = 0
    var c = 0
    var i = 0
    var sc = 0
    var auto = 0
    for (s in snap.sessions) {
        if (groupOf(s) == Group.Automated && s.sessionId !in at) {
            auto++
            continue
        }
        when (at[s.sessionId]?.let { if (it.counts || it.stuck) Group.NeedsInput else workGroup(s) } ?: stateGroup(s)) {
            Group.NeedsInput -> b++
            Group.Working, Group.Pinned -> w++
            Group.Idle -> i++
            Group.Completed -> c++
            Group.Scheduled -> sc++
            // Never from stateGroup: offline sessions are not in `sessions`, so not counted.
            Group.Automated, Group.Offline -> {}
        }
    }
    val here = snap.sessions.mapTo(HashSet()) { it.sessionId }
    b += assistants.count { it.counts && it.id !in here }
    return Counts(b, w, c, i, sc, auto, news = (snap.sessions + snap.offlineSessions).count { it.automated == null && it.news?.seen == false })
}

/** Search terms: plain words match name or summary; `s:<state>` and `n:<text>` narrow. */
data class Filter(val text: String = "", val state: String? = null, val name: String? = null) {
    val isEmpty: Boolean get() = text.isEmpty() && state == null && name == null

    fun matches(s: FleetSession): Boolean {
        val n = s.name.lowercase()
        if (name != null && !n.contains(name)) return false
        if (state != null) {
            val g = stateGroup(s)
            val ok = when {
                state == "needs" || state == "input" || state == "waiting" -> g == Group.NeedsInput
                // Working means the Working group: not idle, scheduled or waiting ones.
                "working".startsWith(state) -> g == Group.Working
                else -> s.state.wire.startsWith(state) ||
                    ("idle".startsWith(state) && g == Group.Idle) ||
                    ("scheduled".startsWith(state) && g == Group.Scheduled)
            }
            if (!ok) return false
        }
        return text.isEmpty() || n.contains(text) || summary(s).lowercase().contains(text) ||
            s.needsYou?.let { plainLine(it.what).lowercase().contains(text) } == true ||
            s.news?.let { plainLine(it.text).lowercase().contains(text) } == true
    }

    companion object {
        fun parse(input: String): Filter {
            var state: String? = null
            var name: String? = null
            val words = mutableListOf<String>()
            for (tok in input.split(Regex("\\s+")).filter { it.isNotEmpty() }) {
                when {
                    tok.startsWith("s:") && tok.length > 2 -> state = tok.substring(2).lowercase()
                    tok.startsWith("n:") && tok.length > 2 -> name = tok.substring(2).lowercase()
                    else -> words += tok.lowercase()
                }
            }
            return Filter(words.joinToString(" "), state, name)
        }
    }
}

/**
 * The row summary: the question a waiting session asks, else what it is doing, led by why it is
 * not simply working when it is not (`waiting on 2 subagents · Running the tests`). Before all
 * that, what is on a board: its own questions, or who has the one it asks.
 */
fun summary(s: FleetSession): String = summary(s, withLine(s))

/** The [summary] for a screen reader; null where that is the one on the row. */
fun summarySpoken(s: FleetSession): String? = s.with?.let { summary(s, withSpoken(s)) }

/** The [summary] in the room that [fits] knows: the name of the session that has the question is cut before the question. */
fun summaryIn(s: FleetSession, fits: (String) -> Boolean): String {
    val whole = summary(s)
    val name = s.with?.name?.let(::oneLine).orEmpty()
    if (fits(whole)) return whole
    fun at(room: Int) = summary(s, withLine(s, room))
    var short = NAME_LEAST
    var long = name.length
    while (long - short > 1) {
        val mid = (short + long) / 2
        if (fits(at(mid))) short = mid else long = mid
    }
    return at(short)
}

private fun summary(s: FleetSession, with: String?): String {
    val raw = if (asks(s)) question(s) ?: s.detail else s.detail
    val text = plainLine(raw ?: "")
    val held = s.automated?.let { t -> t.waitingOn?.let { "waiting on $it" } ?: t.kept?.let { "not removed: $it" } }
    return listOfNotNull(boardLine(s), with, held, activityLabel(s), text).filter { it.isNotEmpty() }.joinToString(" · ")
}

private val CODE_OR_BOLD = Regex("(`+)([^`]+)\\1|(?<!\\S)\\*\\*(?=[^\\s*/])(.*?[^\\s*/])\\*\\*(?![\\w/*])")

/**
 * [text] on one line, without the marks of code and bold. Not by the markdown parser: a row often has
 * bare globs and sums (`2**3`), and those must stay what they are.
 */
fun plainLine(text: String): String = unmarked(oneLine(text))

private fun unmarked(line: String): String =
    CODE_OR_BOLD.replace(line) { m -> m.groupValues[2].ifEmpty { unmarked(m.groupValues[3]) } }

private fun oneLine(text: String): String = text.split(Regex("\\s+")).filter { it.isNotEmpty() }.joinToString(" ")

/** What a session is called where its name is asked for; without one, the short id it has in every list. */
fun nameOrId(s: FleetSession): String = s.name.ifBlank { s.sessionId.take(8) }

/** [s] as its row says it in [mode]: under the Idle header the word "idle" would say that again. */
fun asListed(s: FleetSession, mode: ViewMode): FleetSession {
    val word = activityOf(s) == ActivityKind.Idle && activityLabel(s) == "idle"
    return if (word && mode == ViewMode.State && groupOf(s) == Group.Idle) s.copy(activity = null) else s
}

/** What a row says of its session's news: [text] after [lead], which says what the session waits on. */
data class NewsLine(
    val lead: String,
    val text: String,
    /** Bright, and up to two lines; else grey, on one. */
    val unseen: Boolean,
    /** Under what the session asks or needs, or where it moves or is offline; else it is the row's own line. */
    val under: Boolean,
)

/** The row's words for the news of [s]; null without any, and where something newer has the row. [away]: its machine is offline. */
fun newsLine(s: FleetSession, mode: ViewMode, away: Boolean = false): NewsLine? {
    val news = s.news?.takeIf { s.automated == null } ?: return null
    val text = plainLine(news.text).ifEmpty { return null }
    val under = away || asks(s) || s.needsYou != null || boardAsks(s) > 0 || s.moving != null
    if (under) return if (news.seen) null else NewsLine("", text, unseen = true, under = true)
    val waits = if (activityOf(s) == ActivityKind.Idle) null else activityLabel(s)
    val lead = listOfNotNull(if (mode == ViewMode.Folder) stateLabel(s) else null, waits).joinToString("") { "$it · " }
    return NewsLine(lead, text, unseen = !news.seen, under = false)
}

/** Before what a flag asks for, where no header says it. */
private const val NEEDS_YOU = "needs you: "

/** After what a flag asks for, while its session has other work. */
private const val STILL_WORKING = " · still working"

/** What a flag asks for keeps this many characters, or [STILL_WORKING] goes. */
private const val WHAT_LEAST = 20

/** What a row says of its session's flag: [text], then [tail], which stays when the text is cut ([fit]). */
data class FlagLine(
    val text: String,
    val tail: String,
    /** The shortest [text] may be cut to. */
    val least: Int,
    /** The whole line for a screen reader, where that is another ([withSpoken]). */
    val spoken: String? = null,
)

/**
 * The row's words for the flag of [s], in place of its summary; null without one. [underNeedsInput]:
 * the header over the row says that it needs you.
 */
fun flagLine(s: FleetSession, underNeedsInput: Boolean): FlagLine? {
    val flag = s.needsYou ?: return null
    val lead = if (underNeedsInput) "" else NEEDS_YOU
    fun words(with: String?) = lead + listOf(plainLine(flag.what), if (asks(s)) summary(s, with) else "").filter { it.isNotEmpty() }.joinToString(" · ")
    val spoken = if (asks(s) && s.with != null) words(withSpoken(s)) else null
    return FlagLine(words(withLine(s, NAME_LEAST)), if (stillWorking(s)) STILL_WORKING else "", lead.length + WHAT_LEAST, spoken)
}

/**
 * The line in the room that [fits] knows: whole, else with its text cut for the tail's sake; the
 * text alone (for the row to cut) when too little of it would be left.
 */
fun FlagLine.fit(fits: (String) -> Boolean): String {
    if (tail.isEmpty() || fits(text + tail)) return text + tail
    fun cut(n: Int) = text.take(if (n > 0 && text[n - 1].isHighSurrogate()) n - 1 else n) + "…" + tail
    var short = 0
    var long = text.length
    while (long - short > 1) {
        val mid = (short + long) / 2
        if (fits(cut(mid))) short = mid else long = mid
    }
    // The least counts the ellipsis, as the terminal's columns do.
    return if (short + 1 >= least) cut(short) else text
}

/** Under a flag in full: how long it has stood, and whose reading it is when not the agent's word. */
fun flagNote(flag: NeedsYou, nowMs: Long): String =
    "for ${age(nowMs, flag.since)}" + if (flag.source == FlagSource.Shell) " · read from a waiting script" else ""

/** When the session was created; the start time stands in for older reports. */
fun created(s: FleetSession): Long? = s.createdAt ?: s.startedAt

/** A folder as Claude Code shows it: under the home directory as `~/…`. */
fun tilde(path: String): String {
    val parts = path.split('/', limit = 4)
    return when {
        parts.size == 4 && parts[0] == "" && (parts[1] == "Users" || parts[1] == "home") -> "~/${parts[3]}"
        parts.size == 3 && parts[0] == "" && (parts[1] == "Users" || parts[1] == "home") -> "~"
        else -> path
    }
}

/** The home directory that [s] runs in, as far as its folders tell; null where they don't, or name two. */
fun homeOf(s: FleetSession): String? =
    listOf(startDir(s), s.cwd).filter { it.isNotEmpty() }.map { path ->
        val parts = path.split('/')
        if (parts.size >= 3 && parts[0] == "" && (parts[1] == "Users" || parts[1] == "home") && parts[2].isNotEmpty()) "/${parts[1]}/${parts[2]}" else null
    }.distinct().singleOrNull()

/** [path] with `~` for [home] alone: somebody else's home is said in full. */
fun tilde(path: String, home: String?): String =
    if (home != null && (path == home || path.startsWith("$home/"))) "~" + path.removePrefix(home) else path

/** The folder a session was started in (older agents report only where it runs). */
fun startDir(s: FleetSession): String = s.projectDir.ifEmpty { s.cwd }

data class Section(
    /** Stable identity, for collapsing. */
    val key: String,
    val title: String,
    val sessions: List<FleetSession>,
    /** Whether removing the whole group is offered (state groups only, as in Claude Code). */
    val removable: Boolean,
    val group: Group?,
)

fun groupKey(g: Group): String = "group:${g.title}"

private val stateOrder =
    listOf(Group.Pinned, Group.NeedsInput, Group.Working, Group.Completed, Group.Idle, Group.Scheduled, Group.Automated, Group.Offline)

/** Order inside a group: pinned follow the pin list; the rest Claude Code's `stateOrder`, then newest. */
private val listOrder: Comparator<FleetSession> = Comparator { a, b ->
    val byCreated = compareValues(created(b) ?: Long.MIN_VALUE, created(a) ?: Long.MIN_VALUE)
        .let { if (it != 0) it else a.name.compareTo(b.name) }
    if (a.pinned && b.pinned) {
        val p = compareValues(a.pinOrder ?: Int.MAX_VALUE, b.pinOrder ?: Int.MAX_VALUE)
        return@Comparator if (p != 0) p else byCreated
    }
    // Unstamped (new) sessions list first: a missing stamp counts as the largest.
    val sa = a.order?.toULong() ?: ULong.MAX_VALUE
    val sb = b.order?.toULong() ?: ULong.MAX_VALUE
    val o = sb.compareTo(sa)
    if (o != 0) o else byCreated
}

/** Folder view order inside a project: oldest created first, as Claude Code lists it. */
private val folderOrder: Comparator<FleetSession> = Comparator { a, b ->
    val c = compareValues(created(a) ?: Long.MIN_VALUE, created(b) ?: Long.MIN_VALUE)
    if (c != 0) c else a.name.compareTo(b.name)
}

private data class SectionOf(val key: String, val title: String, val removable: Boolean, val group: Group?)

private fun sectionOf(s: FleetSession, mode: ViewMode): SectionOf {
    val g = groupOf(s)
    if (mode != ViewMode.Folder || g == Group.Pinned || g == Group.Automated) {
        // Removing every automated session would take the one that starts them too.
        return SectionOf(groupKey(g), g.title, mode != ViewMode.Folder && g != Group.Automated, g)
    }
    val key = if (s.project.isEmpty()) "folder:${s.machine}:${startDir(s)}" else "project:${s.project}"
    return SectionOf(key, tilde(startDir(s)), false, null)
}

/** A project's title: the folder most of its sessions started in, alphabetically first on a tie. */
private fun commonTitle(sessions: List<FleetSession>): String =
    sessions.groupingBy { tilde(startDir(it)) }.eachCount().entries
        .sortedWith(compareByDescending<Map.Entry<String, Int>> { it.value }.thenBy { it.key })
        .firstOrNull()?.key.orEmpty()

/** The list: sections in display order, sessions in `hidden` left out. */
fun sections(
    snap: Snapshot,
    filter: Filter = Filter(),
    mode: ViewMode = ViewMode.State,
    hidden: Set<String> = emptySet(),
): List<Section> {
    val order = LinkedHashMap<String, Pair<SectionOf, MutableList<FleetSession>>>()
    for (s in snap.sessions) {
        if (!filter.matches(s) || s.sessionId in hidden) continue
        val sec = sectionOf(s, mode)
        order.getOrPut(sec.key) { sec to mutableListOf() }.second += s
    }
    val pinnedKey = groupKey(Group.Pinned)
    val automatedKey = groupKey(Group.Automated)
    var out = order.values.map { (sec, list) ->
        val cmp = if (mode == ViewMode.Folder && sec.key != pinnedKey && sec.key != automatedKey) folderOrder else listOrder
        val sorted = list.sortedWith(cmp)
        val title = if (mode == ViewMode.Folder && sec.key.startsWith("project:")) commonTitle(sorted) else sec.title
        Section(sec.key, title, sorted, sec.removable, sec.group)
    }
    out = when (mode) {
        ViewMode.State -> out.sortedBy { s -> stateOrder.indexOfFirst { groupKey(it) == s.key } }
        ViewMode.Folder -> {
            val sorted = out.sortedWith(
                compareBy<Section> { it.key != pinnedKey }.thenBy { it.key == automatedKey }.thenBy { it.title }.thenBy { it.key },
            )
            val seen = sorted.groupingBy { it.title }.eachCount()
            sorted.map { if ((seen[it.title] ?: 0) > 1) it.copy(title = "${it.title} · ${it.sessions[0].machine}") else it }
        }
    }
    // Sessions of offline machines: their own group, last, the most lately seen first.
    val offline = snap.offlineSessions
        .filter { filter.matches(it) && it.sessionId !in hidden && snap.sessions.none { s -> s.sessionId == it.sessionId } }
        .sortedWith(compareByDescending<FleetSession> { it.offlineSince ?: Long.MIN_VALUE }.thenBy { it.name }.thenBy { it.sessionId })
    if (offline.isNotEmpty()) out = out + Section(groupKey(Group.Offline), Group.Offline.title, offline, false, Group.Offline)
    return out
}

/** Where an offline session's machine is: still away (since when), or back and listing it again soon. */
data class OfflineMark(
    val machine: String,
    /** Unix ms its machine was last heard from; null when the server did not say. */
    val since: Long?,
    /** The machine is online again; the session reappears in `sessions` shortly (or goes). */
    val reconnecting: Boolean,
)

/** [s]'s mark when it is one of [snap]'s offline sessions (by id); null for a live session. */
fun offlineMark(snap: Snapshot?, s: FleetSession): OfflineMark? = offlineMark(snap, s.sessionId)

fun offlineMark(snap: Snapshot?, sessionId: String): OfflineMark? {
    snap ?: return null
    if (snap.sessions.any { it.sessionId == sessionId }) return null
    val row = snap.offlineSessions.firstOrNull { it.sessionId == sessionId } ?: return null
    val back = snap.machines.any { it.name == row.machine && it.online }
    return OfflineMark(row.machine, row.offlineSince, back)
}

/** Each offline session's mark, by session id. */
fun offlineMarks(snap: Snapshot?): Map<String, OfflineMark> =
    snap?.offlineSessions.orEmpty().mapNotNull { s -> offlineMark(snap, s)?.let { s.sessionId to it } }.toMap()

/** The row's words: `offline since 14:05`, or `reconnecting…` once its machine is back. */
fun offlineNote(m: OfflineMark, nowMs: Long, offset: (Long) -> Long = ::localOffsetMs): String = when {
    m.reconnecting -> "reconnecting…"
    m.since != null -> "offline since ${clockTime(m.since, nowMs, offset)}"
    else -> "offline"
}

/** The session screen's banner, and what an action on it says instead of sending. */
fun offlineMessage(m: OfflineMark, nowMs: Long, offset: (Long) -> Long = ::localOffsetMs): String = when {
    m.reconnecting -> "${m.machine} is back — reconnecting this session…"
    m.since != null -> "${m.machine} is offline since ${clockTime(m.since, nowMs, offset)} — this session reconnects when it's back"
    else -> "${m.machine} is offline — this session reconnects when it's back"
}

/** The state word shown before a summary, and on the session's own screen, where a flag has its bar. */
fun stateLabel(s: FleetSession): String = when {
    stillWorking(s) -> "Working"
    needsOwner(s) -> "Needs input"
    // One with questions on its board goes on meanwhile.
    workGroup(s) == Group.Idle -> "Idle"
    workGroup(s) == Group.Scheduled -> "Scheduled"
    doneButWorking(s) -> "Working"
    else -> stateWord(s.state)
}

private fun stateWord(state: SessionState): String = when (state) {
    SessionState.Blocked -> "Needs input"
    SessionState.Working -> "Working"
    SessionState.Done -> "Done"
    SessionState.Failed -> "Failed"
    SessionState.Stopped -> "Stopped"
    SessionState.Unknown -> "Idle"
}

/**
 * Whether the dot of [s] is that of a session whose process has exited. Not where it waits for an
 * answer, or did by a guess: the terminal draws those by their group too, whatever became of the process.
 */
fun exited(s: FleetSession): Boolean =
    !processAlive(s) && stateGroup(s) != Group.NeedsInput && s.state != SessionState.Blocked && !(s.guessed && s.state == SessionState.Working)

/** Whether the session's Claude Code process still runs (`claude agents` reports a status only then). */
fun processAlive(s: FleetSession): Boolean = s.status != null

/**
 * Age a row shows: since creation while working or waiting, since it finished once done, since
 * it last did anything while idle or waiting on a wake-up. With a flag up, since that was raised.
 */
fun rowAge(s: FleetSession): Long? {
    s.needsYou?.let { return it.since }
    val g = stateGroup(s)
    val since = s.activity?.since
    if ((g == Group.Idle || g == Group.Scheduled) && since != null) return since
    return finishedOrCreated(s)
}

private fun finishedOrCreated(s: FleetSession): Long? = when {
    doneButWorking(s) -> created(s)
    else -> finishedAt(s)
}

private fun finishedAt(s: FleetSession): Long? = when (s.state) {
    SessionState.Done, SessionState.Failed, SessionState.Stopped -> s.finishedAt ?: created(s)
    else -> created(s)
}

/** `42s`, `5m`, `3h`, `2d` (as `util::human_duration`). */
fun humanDuration(ms: Long): String {
    val s = (ms / 1000).coerceAtLeast(0)
    return when {
        s < 60 -> "${s}s"
        s < 3600 -> "${s / 60}m"
        s < 86_400 -> "${s / 3600}h"
        else -> "${s / 86_400}d"
    }
}

fun age(nowMs: Long, since: Long?): String = since?.let { humanDuration(nowMs - it) }.orEmpty()

/** Colour family of a PR. */
enum class PrTone { Merged, Attention, Passing, Muted }

fun prTone(pr: PrInfo): PrTone = when {
    pr.state == "merged" -> PrTone.Merged
    pr.state == "open" && (pr.checksFailed > 0 || pr.checksPending > 0) -> PrTone.Attention
    pr.state == "open" -> PrTone.Passing
    else -> PrTone.Muted
}

/** A session's PRs, newest first, with the legacy single badge standing in for older agents. */
fun prsOf(s: FleetSession): List<PrInfo> =
    s.prs.ifEmpty { listOfNotNull(s.pr?.let { PrInfo(number = it.number, url = it.url, state = it.state) }) }

/**
 * Whether the list's dot for [s] moves: the session is [atWork], or, with a flag up, still has
 * other work ([stillWorking]).
 */
fun pulses(s: FleetSession): Boolean = if (s.needsYou != null) stillWorking(s) else atWork(s)

/**
 * Whether the session works now, running a turn (activity active) or waiting on work it started
 * (background). Not idle, scheduled, waiting and finished ones. A flag makes no difference.
 * Older agents report no activity: then a busy status (or a working state with a live process) counts.
 */
fun atWork(s: FleetSession): Boolean {
    if (asks(s)) return false
    if (doneButWorking(s)) return true
    if (s.state != SessionState.Working && s.state != SessionState.Unknown) return false
    return when (activityOf(s)) {
        ActivityKind.Active, ActivityKind.Background, ActivityKind.Stalled -> true
        ActivityKind.Idle, ActivityKind.Scheduled -> false
        else -> s.status != null && s.status != SessionStatus.Idle
    }
}

/**
 * Whether a question or an approval of [s] itself is open. Claude Code also calls a session blocked
 * by a guess, from its last words: that one sits idle, or has no process that could ask.
 */
fun asksItself(s: FleetSession): Boolean =
    s.dialogHook != null || (asks(s) && processAlive(s) && s.status != SessionStatus.Idle)

/**
 * Whether [s] neither works on a turn nor asks something itself: it has read all that it was sent.
 * One listed as done may still do either, which only its status says.
 */
fun isQuiet(s: FleetSession): Boolean = (!processAlive(s) || s.status == SessionStatus.Idle) && !runningTurn(s) && !asksItself(s)

/** Whether [s] is running a turn right now (the transcript shows "working…" at its end). */
fun runningTurn(s: FleetSession): Boolean {
    if (asks(s)) return false
    if (s.state != SessionState.Working && s.state != SessionState.Unknown) return false
    return when (activityOf(s)) {
        // Stalled: the turn runs, retrying the model API.
        ActivityKind.Active, ActivityKind.Stalled -> true
        null -> s.status == SessionStatus.Busy
        else -> false
    }
}
