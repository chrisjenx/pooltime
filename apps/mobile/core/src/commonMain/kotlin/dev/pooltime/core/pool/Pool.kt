package dev.pooltime.core.pool

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

// The pool's own JSON documents (`/api/v1/status`, `/api/v1/analytics/burn`), as far as the phone
// shows them. Unknown fields are ignored (FleetJson), so the pool can grow without breaking the app.

@Serializable
data class PoolStatus(
    val accounts: List<PoolAccount> = emptyList(),
    val counts: PoolCounts = PoolCounts(),
    val pool: PoolTotals = PoolTotals(),
    val version: String? = null,
    val now: String? = null,
)

@Serializable
data class PoolCounts(
    @SerialName("needs_login") val needsLogin: Int = 0,
    @SerialName("expiring_today") val expiringToday: Int = 0,
    val expiring: Int = 0,
)

@Serializable
data class PoolTotals(
    @SerialName("seven_day_left_total") val sevenDayLeft: Double = 0.0,
    @SerialName("seven_day_used_total") val sevenDayUsed: Double = 0.0,
    val accounts: Int = 0,
    val available: Int = 0,
)

@Serializable
data class PoolAccount(
    val id: String,
    val provider: String = "anthropic",
    /** `ready | needs_login | rate_limited | billing | access_denied | expiring | erroring`. */
    val status: String = "ready",
    val reason: String? = null,
    val until: String? = null,
    @SerialName("class") val errorClass: String? = null,
    val count: Int? = null,
    val windows: List<UsageWindow> = emptyList(),
    @SerialName("seven_day_used") val sevenDayUsed: Double? = null,
    @SerialName("expires_at") val expiresAt: String? = null,
    @SerialName("refresh_expires_at") val refreshExpiresAt: String? = null,
    val plan: String? = null,
    @SerialName("in_flight") val inFlight: Int = 0,
    @SerialName("last_used_at") val lastUsedAt: String? = null,
)

@Serializable
data class UsageWindow(
    /** `5h`, `7d`, or `7d-<model>` for a per-model weekly window. */
    val key: String,
    val model: String? = null,
    val utilization: Double = 0.0,
    val reset: String? = null,
    @SerialName("reset_estimated") val resetEstimated: Boolean = false,
)

@Serializable
data class PoolBurn(
    val weeks: List<BurnWeek> = emptyList(),
    val forecast: Forecast? = null,
    val runway: Runway? = null,
)

@Serializable
data class BurnWeek(
    val week: String,
    val start: String? = null,
    @SerialName("subs_used") val subsUsed: Double = 0.0,
)

@Serializable
data class Forecast(
    val week: String,
    @SerialName("subs_used_so_far") val usedSoFar: Double = 0.0,
    @SerialName("elapsed_fraction") val elapsed: Double = 0.0,
    val projected: Double = 0.0,
    val accounts: Int = 0,
)

@Serializable
data class Runway(
    /** `unknown | lasts | short | out`. */
    val state: String = "unknown",
    @SerialName("exhausts_at") val exhaustsAt: String? = null,
    @SerialName("next_reset") val nextReset: String? = null,
    @SerialName("short_by_secs") val shortBySecs: Long? = null,
    @SerialName("at_risk") val atRisk: Boolean = false,
    @SerialName("low_confidence") val lowConfidence: Boolean = false,
)

/** How an account's state reads on the phone, and whether it is a problem the owner should act on. */
enum class Health { Good, Warn, Bad }

data class AccountView(
    val id: String,
    val provider: String,
    val plan: String?,
    val label: String,
    val detail: String?,
    val health: Health,
    /** 0..1 per window, in the order 5-hour, 7-day, then per-model weekly windows. */
    val bars: List<Bar>,
    val inFlight: Int,
)

data class Bar(val label: String, val used: Double, val reset: String?)

data class PoolSummary(
    /** e.g. "2 of 7 accounts available". */
    val available: String,
    /**
     * e.g. "4.8 of 7 subscriptions used this week · on pace for 6.2": what the pool consumed since
     * the week began (it never drops within a week). Without a forecast, the rolling 7-day figure.
     */
    val used: String,
    /** Fraction of the pool's weekly capacity used, 0..1 (the same figure as [used]). */
    val usedFraction: Double,
    /**
     * e.g. "2.2 left now": the rolling headroom (the accounts' 7-day windows summed). It jumps up
     * when an account's window resets, so it is shown beside the week's use, never as usage.
     */
    val left: String,
    val runway: String,
    val runwayHealth: Health,
    val attention: String?,
    val weeks: List<BurnWeek>,
    val accounts: List<AccountView>,
)

/** The Pool tab's model, from the two documents; [nowMs] for relative times. */
fun summarize(status: PoolStatus, burn: PoolBurn?, nowMs: Long): PoolSummary {
    val t = status.pool
    val total = if (t.accounts > 0) t.accounts.toDouble() else (t.sevenDayLeft + t.sevenDayUsed)
    val r = burn?.runway
    val runway = when (r?.state) {
        "lasts" -> "Lasts until the weekly reset" + (r.nextReset?.let { " (" + relative(it, nowMs) + ")" } ?: "")
        "short" -> "Runs out " + (r.exhaustsAt?.let { relative(it, nowMs) } ?: "before the reset") +
            (r.shortBySecs?.let { ", ${hours(it)} before the reset" } ?: "")
        "out" -> "Out of quota" + (r.nextReset?.let { " until " + relative(it, nowMs) } ?: "")
        else -> "Not enough history for a forecast yet"
    } + if (r?.lowConfidence == true) " (rough)" else ""
    val runwayHealth = when (r?.state) {
        "out" -> Health.Bad
        "short" -> if (r.atRisk) Health.Bad else Health.Warn
        "lasts" -> Health.Good
        else -> Health.Warn
    }
    val attention = buildList {
        if (status.counts.needsLogin > 0) add("${status.counts.needsLogin} need${if (status.counts.needsLogin == 1) "s" else ""} login")
        if (status.counts.expiringToday > 0) add("${status.counts.expiringToday} expiring today")
        else if (status.counts.expiring > 0) add("${status.counts.expiring} expiring soon")
    }.joinToString(" · ").ifEmpty { null }
    val f = burn?.forecast
    val used = if (f != null) {
        "${one(f.usedSoFar)} of ${one(total)} subscriptions used this week" +
            (if (f.elapsed > 0 && f.projected > 0) " · on pace for ${one(f.projected)}" else "")
    } else {
        "${one(t.sevenDayUsed)} of ${one(total)} subscriptions used in the last 7 days"
    }
    val usedAmount = f?.usedSoFar ?: t.sevenDayUsed
    return PoolSummary(
        available = "${t.available} of ${t.accounts} accounts available",
        used = used,
        usedFraction = if (total > 0) (usedAmount / total).coerceIn(0.0, 1.0) else 0.0,
        left = "${one(t.sevenDayLeft)} left now",
        runway = runway,
        runwayHealth = runwayHealth,
        attention = attention,
        weeks = burn?.weeks.orEmpty().takeLast(8),
        accounts = status.accounts.map { accountView(it, nowMs) }
            .sortedWith(compareByDescending<AccountView> { it.health.ordinal }.thenBy { it.id }),
    )
}

fun accountView(a: PoolAccount, nowMs: Long): AccountView {
    val (label, health) = when (a.status) {
        "ready" -> "Ready" to Health.Good
        "expiring" -> "Login expiring" to Health.Warn
        "rate_limited" -> "Rate limited" to Health.Warn
        "erroring" -> "Erroring" to Health.Warn
        "needs_login" -> "Needs login" to Health.Bad
        "billing" -> "Billing problem" to Health.Bad
        "access_denied" -> "Access denied" to Health.Bad
        else -> a.status.replace('_', ' ').replaceFirstChar { it.uppercase() } to Health.Warn
    }
    val detail = when (a.status) {
        "rate_limited", "access_denied" -> a.until?.let { "until " + relative(it, nowMs) }
        "expiring" -> (a.until ?: a.refreshExpiresAt ?: a.expiresAt)?.let { "login ends " + relative(it, nowMs) }
        "erroring" -> listOfNotNull(a.errorClass, a.count?.let { "×$it" }).joinToString(" ").ifEmpty { null }
        "needs_login" -> when (a.reason) {
            "never_logged_in" -> "never logged in"
            "refresh_token_dead" -> "login expired"
            else -> a.reason?.replace('_', ' ')
        }
        else -> null
    }
    val order = { k: String -> when (k) { "5h" -> 0; "7d" -> 1; else -> 2 } }
    val bars = a.windows.sortedWith(compareBy({ order(it.key) }, { it.key })).map { w ->
        val name = when {
            w.key == "5h" -> "5-hour"
            w.key == "7d" -> "7-day"
            w.key.startsWith("7d-") -> "7-day " + (w.model ?: w.key.removePrefix("7d-"))
            else -> w.key
        }
        Bar(name, w.utilization.coerceIn(0.0, 1.0), w.reset?.let { (if (w.resetEstimated) "resets ~" else "resets ") + relative(it, nowMs) })
    }
    return AccountView(a.id, a.provider, a.plan, label, detail, health, bars, a.inFlight)
}

private fun one(x: Double): String {
    val t = kotlin.math.round(x * 10) / 10
    return if (t == kotlin.math.floor(t)) t.toLong().toString() else t.toString()
}

private fun hours(secs: Long): String = when {
    secs < 3600 -> "${secs / 60} min"
    secs < 48 * 3600 -> "${secs / 3600} h"
    else -> "${secs / 86400} days"
}

/** "in 3 h", "in 2 days", "5 min ago" from an RFC 3339 time. */
fun relative(rfc3339: String, nowMs: Long): String {
    val at = parseRfc3339(rfc3339) ?: return rfc3339
    val d = (at - nowMs) / 1000
    val abs = kotlin.math.abs(d)
    val span = when {
        abs < 60 -> return if (d >= 0) "now" else "just now"
        abs < 3600 -> "${abs / 60} min"
        abs < 48 * 3600 -> "${abs / 3600} h"
        else -> "${abs / 86400} days"
    }
    return if (d >= 0) "in $span" else "$span ago"
}

/** Milliseconds since the epoch for an RFC 3339 time; null if it is not one. */
fun parseRfc3339(s: String): Long? = runCatching { kotlin.time.Instant.parse(s.trim()).toEpochMilliseconds() }.getOrNull()
