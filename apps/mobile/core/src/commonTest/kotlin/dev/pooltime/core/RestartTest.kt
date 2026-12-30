package dev.pooltime.core

import dev.pooltime.core.machines.byNeed
import dev.pooltime.core.machines.needLook
import dev.pooltime.core.machines.restartView
import dev.pooltime.core.machines.sentence
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.NotResumed
import dev.pooltime.core.proto.RestartResult
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull

private const val MIN = 60_000L
private const val NOW = 1_000 * 60 * MIN

class RestartTest {
    private val gone = NotResumed("s", "old spike", "at a question", "its folder is gone", "remove it")

    private fun machine(resumed: Int, toCome: Int = 0, vararg failed: NotResumed, others: Int = 8, down: Long? = 7 * MIN, rebooted: Boolean = true) =
        MachineInfo("mini-1", online = true, restart = RestartResult(NOW - 420 * MIN, rebooted, down, resumed, toCome, others, failed.toList()))

    private fun line(m: MachineInfo) = restartView(m, NOW)!!.let { listOfNotNull(it.text, it.look, it.others).joinToString(" · ") }

    /** The view says the same (`view/tests/restart.rs`). */
    @Test
    fun saysWhatARestartCameTo() {
        for ((m, text) in listOf(
            machine(5) to "Restarted 7h ago, down 7m · 5 of 5 sessions resumed · 8 others idle or done",
            machine(2, 3) to "Restarted 7h ago, down 7m · 2 of 5 sessions resumed, 3 to come · 8 others idle or done",
            machine(3, 0, gone, gone) to "Restarted 7h ago, down 7m · 3 of 5 sessions resumed · 2 did not · 8 others idle or done",
            machine(1, others = 1, down = null) to "Restarted 7h ago · 1 of 1 session resumed · 1 other idle or done",
            machine(0) to "Restarted 7h ago, down 7m · no session was at work · 8 idle or done",
            machine(2, others = 0, down = null, rebooted = false) to "Sessions were cut off 7h ago · 2 of 2 sessions resumed",
        )) assertEquals(text, line(m))
        assertEquals("Was at a question. Its folder is gone. Remove it.", gone.sentence())
        assertNull(restartView(machine(5).copy(online = false), NOW))
        assertNull(restartView(MachineInfo("old", online = true), NOW))
    }

    @Test
    fun onlyWhatDidNotResumeCallsForALook() {
        val well = machine(5)
        val bad = machine(3, 0, gone)
        assertNull(needLook(listOf(well, bad.copy(online = false))))
        assertEquals("1 session did not resume", needLook(listOf(well, bad)))
        assertEquals("2 sessions did not resume", needLook(listOf(bad, bad)))
        assertEquals(listOf(bad, well), byNeed(listOf(well, bad)))
    }
}
