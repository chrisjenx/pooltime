package dev.pooltime.core.machines

import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.NotResumed
import dev.pooltime.core.proto.RestartResult
import dev.pooltime.core.sessions.age

/** What a machine's last restart came to, as its card says it. The view's machines screen reads the same (`view/machines.rs`). */
data class RestartView(
    /** `Restarted 7h ago · 3 sessions resumed` */
    val text: String,
    /** What of it needs a look: `2 did not`. */
    val look: String?,
    val failed: List<NotResumed>,
)

/** Null when the machine is offline or has nothing to say of it. */
fun restartView(m: MachineInfo, nowMs: Long): RestartView? {
    val r = m.restart?.takeIf { m.online } ?: return null
    val ago = age(nowMs, r.at)
    val failed = r.failed.size
    val what = when {
        r.resumed == 0 && r.toCome == 0 -> if (failed == 0) " · no session was at work" else ""
        r.resumed == 0 -> " · ${sessions(r.toCome)} still to resume"
        r.toCome == 0 -> " · ${sessions(r.resumed)} resumed"
        else -> " · ${sessions(r.resumed)} resumed, ${r.toCome} to come"
    }
    return RestartView(
        text = (if (r.rebooted) "Restarted $ago ago" else "Sessions were cut off $ago ago") + what,
        look = when {
            failed == 0 -> null
            r.resumed + r.toCome == 0 -> "${sessions(failed)} did not resume"
            else -> "$failed did not"
        },
        failed = r.failed,
    )
}

/** What the title line adds about sessions that did not resume after a restart: `2 sessions did not resume`. */
fun notResumed(machines: List<MachineInfo>): String? =
    machines.filter { it.online }.sumOf { it.restart.failures() }.takeIf { it > 0 }?.let { "${sessions(it)} did not resume" }

/** `Its folder is gone. Remove it.` */
fun NotResumed.sentence(): String = listOfNotNull(why, next).joinToString(" ") { it.replaceFirstChar(Char::uppercase) + "." }

internal fun RestartResult?.failures(): Int = this?.failed?.size ?: 0

private fun sessions(n: Int): String = if (n == 1) "1 session" else "$n sessions"
