package dev.pooltime.core

import dev.pooltime.core.fixtures.Fixtures
import dev.pooltime.core.pool.Health
import dev.pooltime.core.pool.PoolBurn
import dev.pooltime.core.pool.PoolStatus
import dev.pooltime.core.pool.parseRfc3339
import dev.pooltime.core.pool.relative
import dev.pooltime.core.pool.summarize
import dev.pooltime.core.proto.FleetJson
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class PoolTest {
    private val status = FleetJson.decodeFromString(PoolStatus.serializer(), Fixtures.poolStatusJson)
    private val burn = FleetJson.decodeFromString(PoolBurn.serializer(), Fixtures.poolBurnJson)
    private val now = parseRfc3339(status.now!!)!!

    @Test
    fun the_pool_documents_parse() {
        assertEquals(7, status.accounts.size)
        assertEquals(2, status.pool.available)
        assertEquals(2, status.counts.needsLogin)
        assertEquals("short", burn.runway?.state)
        assertEquals(12, burn.weeks.size)
        val personal = status.accounts.first { it.id == "personal" }
        assertEquals(listOf("5h", "7d", "7d-fable"), personal.windows.map { it.key })
    }

    @Test
    fun the_summary_reads_in_words() {
        val s = summarize(status, burn, now)
        assertEquals("2 of 7 accounts available", s.available)
        // This week's use (4.87, on pace for 6.2), not the rolling windows' sum (4.79).
        assertEquals("4.9 of 7 subscriptions used this week · on pace for 6.2", s.used)
        assertEquals(4.87 / 7, s.usedFraction, 1e-9)
        assertEquals("2.2 left now", s.left)
        // Without the burn report: the rolling figure, said as such.
        assertEquals("4.8 of 7 subscriptions used in the last 7 days", summarize(status, null, now).used)
        assertTrue(s.runway.startsWith("Runs out in 31 h"), s.runway)
        assertTrue(s.runway.contains("14 h before the reset"), s.runway)
        assertEquals(Health.Bad, s.runwayHealth)
        assertEquals("2 need login · 1 expiring soon", s.attention)
        assertEquals(8, s.weeks.size)
        // Problems first.
        assertEquals(Health.Bad, s.accounts.first().health)
        assertEquals(Health.Good, s.accounts.last().health)
    }

    @Test
    fun accounts_show_state_reason_and_bars() {
        val s = summarize(status, burn, now)
        val limited = s.accounts.first { it.id == "team-2" }
        assertEquals("Rate limited", limited.label)
        assertEquals("until in 3 h", limited.detail)
        val personal = s.accounts.first { it.id == "personal" }
        assertEquals(listOf("5-hour", "7-day", "7-day fable"), personal.bars.map { it.label }.map { it.substringBefore(" (") })
        assertEquals(0.25, personal.bars[0].used)
        assertEquals("resets in 3 h", personal.bars[0].reset)
        val spare = s.accounts.first { it.id == "spare" }
        assertEquals("never logged in", spare.detail)
        assertTrue(spare.bars.isEmpty())
    }

    @Test
    fun times_parse_and_read_relative() {
        assertEquals(0L, parseRfc3339("1970-01-01T00:00:00Z"))
        assertEquals(3_600_000L, parseRfc3339("1970-01-01T02:00:00+01:00"))
        assertNull(parseRfc3339("tomorrow"))
        assertEquals("in 2 days", relative("1970-01-03T00:00:00Z", 0))
        assertEquals("5 min ago", relative("1970-01-01T00:00:00Z", 300_000))
        assertNotNull(burn.forecast)
    }
}
