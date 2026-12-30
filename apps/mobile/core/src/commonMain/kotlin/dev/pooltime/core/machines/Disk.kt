package dev.pooltime.core.machines

import dev.pooltime.core.proto.Cleanup
import dev.pooltime.core.proto.DiskUse
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.sessions.age
import kotlin.math.roundToInt
import kotlin.math.roundToLong

/** Below this share free, a disk needs a look. */
private const val LOW = 0.10

/** Below this share free, the machine's card says what takes the space. */
private const val HALF = 0.50
private const val DAY_MS = 24 * 3_600_000L

/** The most a machine reports of its cleanups. */
private const val CLEANED_KEPT = 20

/** A machine's disk, as its card says it. The view's machines screen reads the same (`view/machines.rs`). */
data class DiskView(
    /** Adds up to a hundred with the free share, which never reads as a limit it is just under. */
    val usedPercent: Int,
    /** `453 GB free of 994 GB` */
    val free: String,
    /** 0 to 1. */
    val used: Float,
    /** Under a tenth free. */
    val low: Boolean,
    /** What the cleanup removes by itself, and what only the owner can; null with half the disk free or nothing measured. */
    val clears: String?,
    val keeps: String?,
)

/** Null when the machine is offline or doesn't say. */
fun diskView(m: MachineInfo): DiskView? {
    if (!m.online) return null
    val free = m.resources.diskFreeBytes ?: return null
    val total = m.resources.diskTotalBytes?.takeIf { it > 0 } ?: return null
    val share = (free.toDouble() / total).coerceIn(0.0, 1.0)
    val uses = m.resources.diskUse.filter { it.bytes > 0 }.takeIf { share < HALF }.orEmpty()
    return DiskView(
        usedPercent = 100 - percent(share),
        free = "${diskSize(free)} free of ${diskSize(total)}",
        used = (1 - share).toFloat(),
        low = share < LOW,
        clears = names(uses.filter { it.trimmed }),
        keeps = names(uses.filterNot { it.trimmed }),
    )
}

/** Those the title names first (a low disk, a session that did not resume), then those under strain, the others as they came, offline ones last. */
fun byNeed(machines: List<MachineInfo>): List<MachineInfo> =
    machines.sortedBy {
        when {
            !it.online -> 3
            diskView(it)?.low == true || it.restart.failures() > 0 -> 0
            strains(it).isNotEmpty() -> 1
            else -> 2
        }
    }

/** What the title line adds about machines that need a look; null: nothing. */
fun needLook(machines: List<MachineInfo>): String? =
    listOfNotNull(notResumed(machines), lowDisks(machines)).joinToString(" · ").ifEmpty { null }

/** What the title line adds about disks that need a look: `mini-4 disk low`, `2 disks low`. */
fun lowDisks(machines: List<MachineInfo>): String? {
    val low = machines.filter { diskView(it)?.low == true }
    return when (low.size) {
        0 -> null
        1 -> "${low[0].name} disk low"
        else -> "${low.size} disks low"
    }
}

/** `Cleaned 38 GB in 24h · build-cache-1 2h ago (21 GB, why)`; [cleaned] is most recent first. */
fun cleanedLine(cleaned: List<Cleanup>, nowMs: Long): String? {
    val last = cleaned.firstOrNull() ?: return null
    val day = cleaned.filter { nowMs - it.at < DAY_MS }
    // Older ones of the day are no longer reported.
    val over = if (day.size >= CLEANED_KEPT) "over " else ""
    val total = if (day.size > 1) "$over${diskSize(day.sumOf { it.bytes })} in 24h · " else ""
    val what = listOf(diskSize(last.bytes), last.reason).filter { it.isNotEmpty() }.joinToString(", ")
    return "Cleaned $total${cleanedName(last.path)} ${age(nowMs, last.at)} ago ($what)"
}

/** A folder's name, and the one it is in where the name alone says nothing (`daemon/9.9.2`). The view's `cleaned_name`. */
private fun cleanedName(path: String): String {
    val name = path.substringAfterLast('/')
    if (name.firstOrNull()?.let { it == '.' || it in '0'..'9' } != true) return name
    return path.substringBeforeLast('/', "").substringAfterLast('/').let { if (it.isEmpty()) name else "$it/$name" }
}

/** A line never breaks between a name and its size. */
internal const val NBSP = '\u00A0'

private fun names(uses: List<DiskUse>): String? =
    uses.sortedByDescending { it.bytes }.joinToString(" · ") { it.name + NBSP + diskSize(it.bytes).replace(' ', NBSP) }.ifEmpty { null }

/** In whole percent. Just under a limit never reads as the limit. */
private fun percent(share: Double): Int {
    val near = (share * 100).roundToInt()
    return when {
        share < LOW -> near.coerceAtMost(9)
        share < HALF -> near.coerceAtMost(49)
        else -> near
    }
}

/** `129 GB`, `3.1 GB`, `5 GB`: a decimal only where it says something. */
internal fun diskSize(bytes: Long): String {
    val units = listOf("B", "KB", "MB", "GB", "TB")
    var v = bytes.toDouble()
    var unit = 0
    while (v >= 1024 && unit < units.lastIndex) {
        v /= 1024
        unit++
    }
    val tenths = (v * 10).roundToLong()
    val text = if (tenths >= 100 || tenths % 10 == 0L) "${v.roundToLong()}" else "${tenths / 10}.${tenths % 10}"
    return "$text ${units[unit]}"
}
