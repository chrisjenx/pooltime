package dev.pooltime.core

import dev.pooltime.core.machines.byNeed
import dev.pooltime.core.machines.cleanedLine
import dev.pooltime.core.machines.diskSize
import dev.pooltime.core.machines.diskView
import dev.pooltime.core.machines.lowDisks
import dev.pooltime.core.proto.Cleanup
import dev.pooltime.core.proto.DiskUse
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.Resources
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

private const val GB = 1L shl 30
private const val HOUR = 3_600_000L

class DiskTest {
    private fun machine(freeGb: Long, name: String = "mini-1", online: Boolean = true) = MachineInfo(
        name = name,
        online = online,
        resources = Resources(
            diskFreeBytes = freeGb * GB,
            diskTotalBytes = 1000 * GB,
            diskUse = listOf(
                DiskUse("Worktrees", 126 * GB, trimmed = true),
                DiskUse("Gradle", 129 * GB, trimmed = true),
                DiskUse("Android emulators", 29 * GB),
                DiskUse("Rust", 0),
            ),
        ),
    )

    @Test
    fun saysWhatTakesTheSpaceUnderHalfFree() {
        val d = diskView(machine(460))!!
        assertEquals("46% free", d.share)
        assertEquals("460 GB free of 1000 GB", d.free)
        // No-break spaces before the size and in it: a line never breaks between a name and its size.
        assertEquals("Gradle\u00A0129\u00A0GB · Worktrees\u00A0126\u00A0GB", d.clears)
        assertEquals("Android emulators\u00A029\u00A0GB", d.keeps)
        assertFalse(d.low)
        assertEquals("49% free", diskView(machine(499))!!.share)
    }

    @Test
    fun aHalfFreeDiskHasNoLists() {
        val d = diskView(machine(500))!!
        assertEquals("50% free", d.share)
        assertNull(d.clears)
        assertNull(d.keeps)
    }

    @Test
    fun aLowDiskIsNamedInTheTitle() {
        assertTrue(diskView(machine(99))!!.low)
        assertEquals("9% free", diskView(machine(99))!!.share)
        assertNull(lowDisks(listOf(machine(100), machine(20, online = false))))
        assertEquals("mini-4 disk low", lowDisks(listOf(machine(460), machine(60, "mini-4"))))
        assertEquals("2 disks low", lowDisks(listOf(machine(60), machine(60, "mini-4"))))
    }

    @Test
    fun aLowDiskComesFirstAndAnOfflineMachineLast() {
        val all = listOf(machine(460, "a", online = false), machine(460, "b"), machine(460, "c"), machine(60, "d"))
        assertEquals(listOf("d", "b", "c", "a"), byNeed(all).map { it.name })
    }

    @Test
    fun saysWhatWasCleaned() {
        val now = 100 * HOUR
        val last = Cleanup(now - 2 * HOUR, "~/.gradle/caches/build-cache-1", 21 * GB, "not written to for 3 days")
        val older = Cleanup(now - 30 * HOUR, "~/x/old", 9 * GB, "merged")
        assertNull(cleanedLine(emptyList(), now))
        assertEquals("Cleaned build-cache-1 2h ago (21 GB, not written to for 3 days)", cleanedLine(listOf(last, older), now))
        val more = Cleanup(now - 5 * HOUR, "~/x/fix-login", 3 * GB, "merged")
        assertEquals("Cleaned 24 GB in 24h · build-cache-1 2h ago (21 GB, not written to for 3 days)", cleanedLine(listOf(last, more, older), now))
        assertTrue(cleanedLine(List(20) { last }, now)!!.startsWith("Cleaned over 420 GB in 24h"))
    }

    @Test
    fun aCleanedFolderWhoseNameSaysNothingComesWithTheOneAbove() {
        fun line(path: String) = cleanedLine(listOf(Cleanup(HOUR, path, GB, "old")), 3 * HOUR)
        assertEquals("Cleaned daemon/9.9.2 2h ago (1 GB, old)", line("~/.gradle/daemon/9.9.2"))
        assertEquals("Cleaned .gradle/.tmp 2h ago (1 GB, old)", line("~/.gradle/.tmp"))
        assertEquals("Cleaned .tmp 2h ago (1 GB, old)", line(".tmp"))
    }

    @Test
    fun sizesAreShort() {
        assertEquals("129 GB", diskSize(129 * GB))
        assertEquals("3.1 GB", diskSize(31 * GB / 10))
        assertEquals("5 GB", diskSize(5 * GB))
        assertEquals("0 B", diskSize(0))
    }

    @Test
    fun readsTheServersNames() {
        val r = FleetJson.decodeFromString(
            Resources.serializer(),
            """{"disk_use":[{"name":"Gradle","bytes":5,"trimmed":true}],"cleaned":[{"at":7,"path":"/a/b","bytes":3,"reason":"old"}]}""",
        )
        assertEquals(listOf(DiskUse("Gradle", 5, trimmed = true)), r.diskUse)
        assertEquals(listOf(Cleanup(7, "/a/b", 3, "old")), r.cleaned)
    }
}
