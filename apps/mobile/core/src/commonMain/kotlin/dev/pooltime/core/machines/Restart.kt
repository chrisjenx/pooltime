package dev.pooltime.core.machines

import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.NotResumed
import dev.pooltime.core.proto.RestartResult
import dev.pooltime.core.sessions.age
import dev.pooltime.core.sessions.humanDuration

/** What a machine's last restart came to, as its card says it. The view's machines screen reads the same (`view/machines.rs`). */
data class RestartView(
    /** `Restarted 7h ago, down 7m · 3 of 5 sessions resumed` */
    val text: String,
    /** What of it needs a look: `2 did not`. */
    val look: String?,
    /** `8 others idle or done` */
    val others: String?,
    val failed: List<NotResumed>,
)

/** Null when the machine is offline or has nothing to say of it. */
fun restartView(m: MachineInfo, nowMs: Long): RestartView? {
    val r = m.restart?.takeIf { m.online } ?: return null
    val ago = age(nowMs, r.at)
    val all = r.resumed + r.toCome + r.failed.size
    val whenever = when {
        !r.rebooted -> "Sessions were cut off $ago ago"
        r.downMs != null -> "Restarted $ago ago, down ${humanDuration(r.downMs)}"
        else -> "Restarted $ago ago"
    }
    val what = if (all == 0) "no session was at work" else "${r.resumed} of ${sessions(all)} resumed"
    return RestartView(
        text = "$whenever · $what" + if (r.toCome > 0) ", ${r.toCome} to come" else "",
        look = if (r.failed.isEmpty()) null else "${r.failed.size} did not",
        others = when {
            r.others == 0 -> null
            all == 0 -> "${r.others} idle or done"
            r.others == 1 -> "1 other idle or done"
            else -> "${r.others} others idle or done"
        },
        failed = r.failed,
    )
}

/** What the title line adds about sessions that did not resume after a restart: `2 sessions did not resume`. */
fun notResumed(machines: List<MachineInfo>): String? =
    machines.filter { it.online }.sumOf { it.restart.failures() }.takeIf { it > 0 }?.let { "${sessions(it)} did not resume" }

/** `Was at a question. Its folder is gone. Remove it.` */
fun NotResumed.sentence(): String = listOfNotNull("was $was", why, next).joinToString(" ") { it.replaceFirstChar(Char::uppercase) + "." }

internal fun RestartResult?.failures(): Int = this?.failed?.size ?: 0

private fun sessions(n: Int): String = if (n == 1) "1 session" else "$n sessions"
