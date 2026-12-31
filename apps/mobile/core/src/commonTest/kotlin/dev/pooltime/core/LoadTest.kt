package dev.pooltime.core

import dev.pooltime.core.machines.byNeed
import dev.pooltime.core.machines.cpuMeter
import dev.pooltime.core.machines.diskMeter
import dev.pooltime.core.machines.memoryMeter
import dev.pooltime.core.machines.noUsage
import dev.pooltime.core.machines.slowReason
import dev.pooltime.core.machines.slowReasonInFull
import dev.pooltime.core.machines.strains
import dev.pooltime.core.machines.topUse
import dev.pooltime.core.machines.usageView
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.Load
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.NeedsYou
import dev.pooltime.core.proto.Resources
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.Starts
import dev.pooltime.core.proto.Usage
import dev.pooltime.core.proto.UsageGroup
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

private const val GB = 1L shl 30

class LoadTest {
    private fun group(kind: String, cores: Double = 1.0, gb: Long = 1, session: String? = null, tree: String? = null, project: String? = "app", procs: Int = 1) =
        UsageGroup(kind = kind, cores = cores, memBytes = gb * GB, session = session, worktree = tree, project = project, procs = procs)

    private fun machine(vararg groups: UsageGroup, cores: Double = 4.0, load: Double = 3.0, free: Double = 0.5, pressure: Boolean? = false, name: String = "mini-1") = MachineInfo(
        name = name,
        online = true,
        load = Load(cores = 10, load1 = load, memFree = free, memPressure = pressure, usage = Usage(cores, 60, 0.4, groups.toList())),
        resources = Resources(memTotalBytes = 48 * GB, diskFreeBytes = 400 * GB, diskTotalBytes = 1000 * GB),
    )

    private fun session(id: String, state: SessionState = SessionState.Working, machine: String = "mini-1") =
        FleetSession(machine = machine, sessionId = id, name = "session $id", state = state)

    private fun rows(m: MachineInfo, vararg s: FleetSession) = usageView(m, s.toList())!!.rows

    @Test
    fun aCalmMachine() {
        val m = machine()
        assertEquals("40%", cpuMeter(m)!!.share)
        assertEquals("40% · 4.0 of 10 cores", cpuMeter(m)!!.amount)
        assertEquals("50% · 24 of 48 GB", memoryMeter(m)!!.amount)
        assertEquals("60%", diskMeter(m)!!.share)
        assertEquals(emptyList(), strains(m))
        assertNull(topUse(m, emptyList()))
    }

    /** The same limits as the view's (`strain` in `view/machines.rs`). */
    @Test
    fun whatCountsAsStrain() {
        assertFalse(cpuMeter(machine(cores = 8.4))!!.high)
        assertTrue(cpuMeter(machine(cores = 8.5))!!.high)
        assertEquals("90% · 9.0 of 10 cores, more waiting", cpuMeter(machine(cores = 9.0, load = 30.0))!!.amount)
        // A high load alone is nothing anybody notices.
        assertEquals("40% · 4.0 of 10 cores", cpuMeter(machine(load = 30.0))!!.amount)
        assertEquals(emptyList(), strains(machine(load = 30.0)))
        assertNull(topUse(machine(group("node", 3.0), load = 30.0), emptyList()))
        // Just under a limit never reads as the limit.
        assertEquals(listOf("84%", "89%"), machine(cores = 8.46, free = 0.104).let { listOf(cpuMeter(it)!!.share, memoryMeter(it)!!.share) })
        assertFalse(memoryMeter(machine(free = 0.11))!!.high)
        assertTrue(memoryMeter(machine(free = 0.09))!!.high)
        assertTrue(memoryMeter(machine(pressure = true))!!.high)
        val all = machine(cores = 9.0, free = 0.05).let { it.copy(resources = it.resources.copy(diskFreeBytes = 50 * GB)) }
        assertEquals(listOf("disk low", "memory low", "CPU busy"), strains(all))
    }

    private fun MachineInfo.slow(perSec: Int? = null, project: String? = null) = copy(load = load.copy(starts = Starts(true, perSec, project)))

    /** The same causes as the view's (`slow_text` in `view/machines.rs`). */
    @Test
    fun aMachineThatIsSlowToRespondSaysWhy() {
        val queue = ". They queue in macOS, not for cores."
        val node = group("node", 3.0, 2)
        fun check(m: MachineInfo, strains: List<String>, reason: String?, inFull: String?, card: String?) {
            assertEquals(strains, strains(m))
            assertEquals(reason, slowReason(m))
            assertEquals(inFull, slowReasonInFull(m))
            assertEquals(card, topUse(m, emptyList()))
        }
        val many = "webshop starts 620 programs a second"
        val slow = "slow to respond"
        check(machine(node).slow(620, "webshop"), listOf(slow), many, many + queue, many)
        "620 programs start a second".let { check(machine(node).slow(620), listOf(slow), it, it + queue, it) }
        // With no core free that would be wrong.
        check(machine(node, cores = 9.0).slow(620, "webshop"), listOf(slow, "CPU busy"), many, many, many)
        check(machine(node, cores = 9.0).slow(), listOf(slow, "CPU busy"), null, null, "Top CPU: node, 3.0\u00A0cores")
        check(machine(node, free = 0.05).slow(620, "webshop"), listOf(slow, "memory low"), null, null, "Top memory: node, 2\u00A0GB")
        "No cause found".let { check(machine(node).slow(), listOf(slow), it, it, it) }
        check(machine(node).slow(620, "webshop").copy(online = false), emptyList(), null, null, null)
        assertEquals("40% · 4.0 of 10 cores · load\u00A030", cpuMeter(machine(load = 30.0).slow())!!.amount)
        assertEquals("40% · 4.0 of 10 cores · load\u00A011", cpuMeter(machine(load = 10.1).slow())!!.amount)
        assertEquals("40% · 4.0 of 10 cores", cpuMeter(machine(load = 3.0).slow())!!.amount)
    }

    @Test
    fun strainedMachinesComeFirstAndOnesAwayLast() {
        val away = machine(cores = 10.0, name = "away").copy(online = false)
        val full = machine(name = "full").let { it.copy(resources = it.resources.copy(diskFreeBytes = 50 * GB)) }
        assertEquals(listOf("full", "busy", "calm", "away"), byNeed(listOf(away, machine(name = "calm"), machine(cores = 9.0, name = "busy"), full)).map { it.name })
        assertNull(cpuMeter(away))
        assertNull(memoryMeter(away))
        assertNull(usageView(away, emptyList()))
        assertNull(noUsage(away))
    }

    @Test
    fun anOlderOrFreshAgentSaysWhyThereIsNothing() {
        val old = machine().let { it.copy(load = it.load.copy(usage = null)) }
        val fresh = machine().let { it.copy(load = it.load.copy(usage = Usage())) }
        for (m in listOf(old, fresh)) {
            assertNull(cpuMeter(m))
            assertNull(usageView(m, emptyList()))
        }
        assertEquals("Update pooltime on this machine to see what uses it.", noUsage(old))
        assertEquals("Measuring what uses it…", noUsage(fresh))
        // The load is known without it.
        val loaded = old.copy(load = old.load.copy(load1 = 46.0))
        assertEquals(emptyList(), strains(loaded))
        assertEquals("Load 46 on 10 cores. Update pooltime on this machine to see what uses it.", noUsage(loaded))
        assertNull(noUsage(machine()))
        assertNull(noUsage(MachineInfo("bare", online = true)))
    }

    @Test
    fun buildDaemonsAreOneRowThatNamesTheirSessions() {
        val m = machine(
            group("node", 1.5), group("gradle daemon", 3.0, 5, "a", "nav", procs = 2), group("gradle daemon", 1.0, 4, "b", "login"),
            group("claude", 0.3, 1, "a"), group("claude", 0.4, 2, "b", project = "tools"), group("zsh", 0.1, 0),
        )
        val view = usageView(m, listOf(session("a", SessionState.Done), session("b"), session("a", machine = "mini-2")))!!
        assertEquals(listOf("Gradle daemon ×3", "node", "Claude Code ×2"), view.rows.map { it.what })
        assertEquals("app · 2 worktrees", view.rows[0].place)
        // The one at work first.
        assertEquals(listOf("b", "a"), view.rows[0].sessions.map { it.sessionId })
        assertEquals("2 projects", view.rows[2].place)
        assertEquals(emptyList(), view.rows[2].sessions)
        assertEquals("1 smaller", view.small!!.what)
        // 24 GB in use, 13 of them in groups.
        assertEquals(11 * GB, view.rest.memBytes)
        assertEquals(0.4, view.rest.cores)
    }

    @Test
    fun aMachineShortOfMemoryListsByMemory() {
        val groups = arrayOf(group("node", 3.0, 2), group("java", 0.6, 20))
        assertEquals("Top memory: java, 20\u00A0GB", topUse(machine(*groups, free = 0.05), emptyList()))
        // Short of both: the processor is what makes it slow.
        assertEquals("Top CPU: node, 3.0\u00A0cores", topUse(machine(*groups, free = 0.05, cores = 9.0), emptyList()))
    }

    @Test
    fun theSystemIsNamedWhenItTakesMoreThanAllTheRest() {
        val m = machine(group("node", 0.6), cores = 9.5).let { it.copy(load = it.load.copy(usage = it.load.usage!!.copy(otherCores = 8.9))) }
        assertEquals("Top CPU: System and the rest, 8.9\u00A0cores", topUse(m, emptyList()))
    }

    @Test
    fun saysWhatNobodyNeedsAnyMore() {
        val emulator = group("emulator", 2.0, 3, "a").copy(detail = "Pixel_9")
        fun note(g: UsageGroup, vararg s: FleetSession) = rows(machine(g), *s).single().notes.joinToString(" / ").ifEmpty { null }
        assertEquals("Emulator Pixel_9", rows(machine(emulator)).single().what)
        assertEquals("its session is done, still running", note(emulator, session("a", SessionState.Done)))
        assertNull(note(emulator, session("a")))
        // Done, but it asked its owner for a look.
        assertNull(note(emulator, session("a", SessionState.Done).copy(needsYou = NeedsYou(what = "Look at the start screen"))))
        // Two ids of one session.
        assertEquals("its session is done, still running", note(emulator.copy(sharedWith = listOf("old")), session("a", SessionState.Done).copy(otherIds = listOf("old"))))
        // Its session is not listed: it may still want it.
        assertNull(note(emulator))
        assertNull(note(emulator.copy(sharedWith = listOf("b")), session("a", SessionState.Done)))
        assertEquals("its 2 sessions are done, still running", note(emulator.copy(sharedWith = listOf("b")), session("a", SessionState.Done), session("b", SessionState.Stopped)))
        // A build daemon serves whoever comes next.
        assertNull(note(group("gradle daemon", session = "a"), session("a", SessionState.Done)))
        // However small.
        assertEquals("left behind: its session is gone", note(emulator.copy(cores = 0.0, memBytes = 0, leftBehind = true)))
        assertEquals("draws on the CPU / left behind: its session is gone", note(emulator.copy(warning = "draws on the CPU", leftBehind = true)))
        assertEquals("draws on the CPU", note(emulator.copy(warning = "draws on the CPU"), session("a")))
    }

    @Test
    fun aSessionIsFoundByItsEarlierIds() {
        val s = session("new").copy(otherIds = listOf("old"))
        assertEquals(listOf(s), rows(machine(group("node", session = "old")), s).single().sessions)
    }
}
