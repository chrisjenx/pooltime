package dev.pooltime.core.machines

import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.Starts
import dev.pooltime.core.proto.UsageGroup
import dev.pooltime.core.sessions.Group
import dev.pooltime.core.sessions.stateGroup
import kotlin.math.ceil
import kotlin.math.roundToInt
import kotlin.math.roundToLong

/** Cores in use at or over this share of them is busy. The same limits as the view's (`view/machines.rs`). */
private const val BUSY = 0.85
private const val MEM_FULL = 0.9

/** A row of its own from this much on; the rest are added up in one line. */
private const val SHOWN_CORES = 0.5
private const val SHOWN_MEM = 2L shl 30

private const val SIMULATOR = "ios simulator"
private val DAEMONS = setOf("gradle daemon", "kotlin daemon")

/** What a session has no use for once it is done. */
private val DISPOSABLE = setOf("emulator", SIMULATOR, "headless chrome", "gradle tests")

/** One of a machine's meters: its processor, its memory or its disk. */
data class Meter(
    /** `72%` */
    val share: String,
    /** `97% · 17.4 of 18 cores`, `83% · 40 of 48 GB`, `61 GB free of 994 GB`; null when only the share is known. */
    val amount: String?,
    /** 0 to 1. */
    val used: Float,
    /** Under strain: it needs a look. */
    val high: Boolean,
)

/** Null when the machine is offline, too old to say, or has not measured yet. */
fun cpuMeter(m: MachineInfo): Meter? {
    val cores = m.load.cores.takeIf { m.online && it > 0 } ?: return null
    val usage = m.load.usage?.takeIf { it.secs > 0 } ?: return null
    val share = (usage.cores / cores).coerceIn(0.0, 1.0)
    val percent = percent(share, BUSY)
    // With cores to spare the load alone reads as trouble where there may be none.
    val more = overload(m)?.let { if (share >= BUSY) ", more waiting" else if (slow(m) != null) " · load$NBSP$it" else "" }.orEmpty()
    return Meter(
        share = percent,
        amount = "$percent · ${tenthsText(share * cores)} of $cores cores$more",
        used = share.toFloat(),
        high = share >= BUSY,
    )
}

/** What runs and waits, when that is more than the machine has cores; from agents that measure no use too. */
private fun overload(m: MachineInfo): Int? =
    m.load.load1?.takeIf { m.online && m.load.cores > 0 && it > m.load.cores }?.let { ceil(it).toInt() }

/** Just under a limit never reads as the limit. */
private fun percent(share: Double, limit: Double): String {
    val near = (share * 100).roundToInt()
    return "${if (share < limit) near.coerceAtMost((limit * 100).roundToInt() - 1) else near}%"
}

/** Null when the machine is offline or doesn't say. */
fun memoryMeter(m: MachineInfo): Meter? {
    val used = 1 - (m.load.memFree?.takeIf { m.online } ?: return null).coerceIn(0.0, 1.0)
    val percent = percent(used, MEM_FULL)
    return Meter(
        share = percent,
        amount = m.resources.memTotalBytes?.takeIf { it > 0 }?.let { "$percent · ${gb(it * used)} of ${gb(it.toDouble())} GB" },
        used = used.toFloat(),
        high = m.load.memPressure == true || used >= MEM_FULL,
    )
}

/** The disk's, from what [diskView] says. Null when the machine is offline or doesn't say. */
fun diskMeter(m: MachineInfo): Meter? = diskView(m)?.let { Meter("${it.usedPercent}%", it.free, it.used, it.low) }

/** Why a machine needs a look, a word or two each, the lasting ones first. */
fun strains(m: MachineInfo): List<String> = listOfNotNull(
    "disk low".takeIf { diskView(m)?.low == true },
    "slow to respond".takeIf { slow(m) != null },
    "memory low".takeIf { memoryMeter(m)?.high == true },
    "CPU busy".takeIf { cpuMeter(m)?.high == true },
)

private fun slow(m: MachineInfo): Starts? = m.load.starts?.takeIf { m.online && it.slow }

/** Why a machine is slow to respond, when its other strains don't say it; the same words as the view's (`slow_text`). */
fun slowReason(m: MachineInfo): String? {
    val starts = slow(m) ?: return null
    return when {
        memoryMeter(m)?.high == true -> null
        starts.perSec != null -> starts.project?.let { "$it starts ${starts.perSec} programs a second" } ?: "${starts.perSec} programs start a second"
        cpuMeter(m)?.high == true -> null
        else -> "No cause found"
    }
}

/** The same in full: with cores to spare, what the programs wait for. */
fun slowReasonInFull(m: MachineInfo): String? = slowReason(m)?.let {
    if (slow(m)?.perSec != null && cpuMeter(m)?.high != true) "$it. They queue in macOS, not for cores." else it
}

private fun gb(bytes: Double): Long = (bytes / (1L shl 30)).roundToLong()

/** What a machine's processor and memory go to: a group of processes, or several that are one thing to a person. */
data class UsageRow(
    /** `Gradle daemon ×4` */
    val what: String,
    /** The project, and its worktree when there is just one. */
    val place: String?,
    /** The listed sessions that use it, those still at work first; none for Claude Code itself, which is all of them. */
    val sessions: List<FleetSession>,
    val cores: Double,
    val memBytes: Long,
    /** Why it needs a look: wasteful, nobody needs it any more. */
    val notes: List<String> = emptyList(),
    /** Tells it from the other rows while its counts change. */
    val id: List<String?> = emptyList(),
)

data class UsageView(
    /** The costliest first. */
    val rows: List<UsageRow>,
    /** Rows too small to show, added up. */
    val small: UsageRow?,
    /** The system and everything else. */
    val rest: UsageRow,
    /** Memory is what the machine is short of: the rows are in its order. */
    val byMemory: Boolean,
)

/** Null when the machine is offline, too old to say, or has not measured yet. */
fun usageView(m: MachineInfo, sessions: List<FleetSession>): UsageView? {
    val usage = m.load.usage?.takeIf { m.online && it.secs > 0 } ?: return null
    val here = sessions.filter { it.machine == m.name }
    val byMemory = memoryMeter(m)?.high == true && usage.cores < m.load.cores * BUSY
    val first: (UsageRow) -> Long = { if (byMemory) it.memBytes shr 27 else tenths(it.cores) }
    val second: (UsageRow) -> Long = { if (byMemory) tenths(it.cores) else it.memBytes shr 27 }
    val rows = usage.groups.groupBy(::key).values.map { row(it, here) }
        .sortedWith(compareByDescending(first).thenByDescending(second).thenBy { it.what })
    val (shown, small) = rows.partition { it.notes.isNotEmpty() || it.cores >= SHOWN_CORES || it.memBytes >= SHOWN_MEM }
    return UsageView(
        rows = shown,
        small = small.takeIf { it.isNotEmpty() }?.let {
            UsageRow("${it.size} smaller", null, emptyList(), it.sumOf(UsageRow::cores), it.sumOf(UsageRow::memBytes))
        },
        rest = UsageRow("System and the rest", null, emptyList(), usage.otherCores, restOfMemory(m, rows)),
        byMemory = byMemory,
    )
}

/** `Top CPU: Gradle daemon ×4, 9.2 cores`, for a machine whose processor or memory is under strain. */
fun topUse(m: MachineInfo, sessions: List<FleetSession>): String? {
    if (cpuMeter(m)?.high != true && slow(m) == null && memoryMeter(m)?.high != true) return null
    slowReason(m)?.let { return it }
    val usage = usageView(m, sessions) ?: return null
    val top = usage.rows.firstOrNull()
    if (usage.byMemory) return top?.let { "Top memory: ${it.what}, ${memoryText(it.memBytes).replace(' ', NBSP)}" }
    // The system is what keeps it busy when it takes more than all the rest together. Not said of
    // memory, of which it always holds a good part.
    val known = (usage.rows + listOfNotNull(usage.small)).sumOf { it.cores }
    val most = if (usage.rest.cores > known) usage.rest else top ?: return null
    return "Top CPU: ${most.what}, ${coresText(most.cores).replace(' ', NBSP)}"
}

/** Why an online machine has no [usageView]. */
fun noUsage(m: MachineInfo): String? {
    val why = when {
        !m.online || m.load.cores == 0 -> return null
        m.load.usage == null -> "Update pooltime on this machine to see what uses it."
        m.load.usage.secs == 0 -> "Measuring what uses it…"
        else -> return null
    }
    return overload(m)?.let { "Load $it on ${m.load.cores} cores. $why" } ?: why
}

/** The memory in use that no row holds; 0 when that is not known. */
private fun restOfMemory(m: MachineInfo, rows: List<UsageRow>): Long {
    val total = m.resources.memTotalBytes ?: return 0
    val free = m.load.memFree?.coerceIn(0.0, 1.0) ?: return 0
    return (total * (1 - free)).roundToLong().minus(rows.sumOf { it.memBytes }).coerceAtLeast(0)
}

/** Rounded as shown, so rows don't trade places over what nobody can see. */
private fun tenths(cores: Double): Long = (cores * 10).roundToLong()

/** `9.2 cores` */
fun coresText(cores: Double): String = "${tenthsText(cores)} cores"

fun memoryText(bytes: Long): String = diskSize(bytes)

private fun tenthsText(cores: Double): String = tenths(cores).let { "${it / 10}.${it % 10}" }

/** Build daemons and Claude Code itself come one per worktree or session; apart they hide how much they take together. */
private fun key(g: UsageGroup): List<String?> = when {
    g.kind == SIMULATOR -> listOf(g.kind, g.detail, g.project, g.device)
    g.leftBehind || g.warning != null -> listOf(g.kind, g.detail, g.project, g.worktree, g.session)
    g.kind == "claude" -> listOf(g.kind)
    g.kind in DAEMONS -> listOf(g.kind, g.project)
    else -> listOf(g.kind, g.detail, g.project, g.worktree, g.session)
}

private fun row(gs: List<UsageGroup>, here: List<FleetSession>): UsageRow {
    val g = gs.first()
    val count = when {
        g.kind == "claude" -> gs.size
        g.kind in DAEMONS -> gs.sumOf { it.procs }
        else -> 1
    }
    val ids = if (g.kind == "claude") emptyList() else gs.flatMap { listOfNotNull(it.session) + it.sharedWith }.distinct()
    // One still at work names it.
    val found = ids.map { id -> here.find { it.sessionId == id || id in it.otherIds } }
    val users = found.filterNotNull().distinct().sortedBy(::done)
    // Whoever isn't listed, or started it without saying so, may still want it.
    val unneeded = g.kind in DISPOSABLE && g.session != null && found.all { it != null && done(it) }
    return UsageRow(
        what = name(g) + if (count > 1) " ×$count" else "",
        place = place(gs),
        sessions = users,
        cores = gs.sumOf { it.cores },
        memBytes = gs.sumOf { it.memBytes },
        id = key(g),
        notes = listOfNotNull(
            gs.firstNotNullOfOrNull { it.warning },
            when {
                g.leftBehind -> "left behind: its session is gone"
                !unneeded -> null
                users.size > 1 -> "its ${users.size} sessions are done, still running"
                else -> "its session is done, still running"
            },
        ),
    )
}

/** One that asks its owner something, to look at the emulator say, is not. */
private fun done(s: FleetSession): Boolean = stateGroup(s) == Group.Completed

private fun name(g: UsageGroup): String {
    val kind = when (g.kind) {
        "claude" -> "Claude Code"
        SIMULATOR -> "iOS simulator"
        // A program's own name keeps its letters.
        "emulator", "gradle daemon", "kotlin daemon", "gradle tests", "headless chrome", "chrome", "rust build", "xcode build" ->
            g.kind.replaceFirstChar { it.uppercase() }
        else -> g.kind
    }
    return if (g.detail != null) "$kind ${g.detail}" else kind
}

private fun place(gs: List<UsageGroup>): String? {
    val projects = gs.mapNotNull { it.project }.distinct()
    val trees = gs.mapNotNull { it.worktree }.distinct()
    val project = oneOrCount(projects, "projects") ?: return null
    // Worktrees of several projects say nothing together.
    val tree = if (gs.all { it.project == gs[0].project }) oneOrCount(trees, "worktrees") else null
    return listOfNotNull(project, tree).joinToString(" · ")
}

private fun oneOrCount(all: List<String>, plural: String): String? = when (all.size) {
    0 -> null
    1 -> all[0]
    else -> "${all.size} $plural"
}
