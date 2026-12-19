package dev.pooltime.core.util

import kotlin.time.Clock

fun nowMs(): Long = Clock.System.now().toEpochMilliseconds()

/** The device's offset from UTC (ms) at Unix ms [atMs], daylight saving included. */
expect fun localOffsetMs(atMs: Long): Long

private const val DAY_MS = 86_400_000L
private val WEEKDAYS = listOf("Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun")
private val MONTHS = listOf("Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec")

/**
 * A wall-clock time, short: `14:05` today, `Tue 14:05` within the last week, `3 Dec 14:05`
 * before that. [offset] gives the local zone's UTC offset at an instant (the device's by default).
 */
fun clockTime(atMs: Long, nowMs: Long, offset: (Long) -> Long = ::localOffsetMs): String {
    val local = atMs + offset(atMs)
    val day = local.floorDiv(DAY_MS)
    val today = (nowMs + offset(nowMs)).floorDiv(DAY_MS)
    val minutes = local.mod(DAY_MS) / 60_000
    val hm = "${(minutes / 60).toString().padStart(2, '0')}:${(minutes % 60).toString().padStart(2, '0')}"
    return when {
        day == today -> hm
        // Day 0 (1970-01-01) was a Thursday.
        day in (today - 6) until today -> "${WEEKDAYS[(day + 3).mod(7L).toInt()]} $hm"
        else -> {
            val (_, m, d) = civil(day)
            "$d ${MONTHS[m - 1]} $hm"
        }
    }
}

/** Year, month (1-12) and day of [days] since 1970-01-01 (Howard Hinnant's `civil_from_days`). */
private fun civil(days: Long): Triple<Long, Int, Int> {
    val z = days + 719_468
    val era = z.floorDiv(146_097L)
    val doe = z - era * 146_097
    val yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365
    val doy = doe - (365 * yoe + yoe / 4 - yoe / 100)
    val mp = (5 * doy + 2) / 153
    val d = (doy - (153 * mp + 2) / 5 + 1).toInt()
    val m = (if (mp < 10) mp + 3 else mp - 9).toInt()
    val y = yoe + era * 400 + if (m <= 2) 1 else 0
    return Triple(y, m, d)
}
