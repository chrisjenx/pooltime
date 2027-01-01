package dev.pooltime.ui

import androidx.activity.compose.setContent
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onFirst
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.text.TextLayoutResult
import androidx.test.espresso.Espresso
import com.github.takahirom.roborazzi.captureScreenRoboImage
import dev.pooltime.core.notify.AppForeground
import dev.pooltime.core.proto.Cleanup
import dev.pooltime.core.proto.DiskUse
import dev.pooltime.core.proto.Load
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.NotResumed
import dev.pooltime.core.proto.Resources
import dev.pooltime.core.proto.RestartResult
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.proto.Starts
import dev.pooltime.core.proto.Usage
import dev.pooltime.core.proto.UsageGroup
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.util.nowMs
import dev.pooltime.ui.screens.MACHINES_LINK
import dev.pooltime.ui.screens.MACHINES_SHEET
import dev.pooltime.ui.screens.PROFILE_CHIP
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.koin.compose.KoinIsolatedContext
import org.koin.core.KoinApplication
import org.koin.dsl.koinApplication
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/**
 * The machines sheet behind the title's machine count. Screenshots go to
 * `ui/build/outputs/roborazzi/machines/` with `-Proborazzi.test.record=true`.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w360dp-h780dp-xxhdpi")
class MachinesSheetTest {
    @get:Rule
    val rule = createAndroidComposeRule<androidx.activity.ComponentActivity>()

    private val gb = 1L shl 30

    private fun machine(name: String, free: Long, uses: List<DiskUse>, vararg cleaned: Pair<Int, Cleanup>) = MachineInfo(
        name = name,
        online = true,
        resources = Resources(
            diskFreeBytes = free * gb,
            diskTotalBytes = 994 * gb,
            diskUse = uses,
            cleaned = cleaned.map { (hours, c) -> c.copy(at = nowMs() - hours * 3_600_000L) },
        ),
    )

    private val cache = Cleanup(path = "~/.gradle/caches/build-cache-1", bytes = 21 * gb, reason = "5130 entries not written to for 3 days")
    private val tree = Cleanup(path = "~/git/app/.claude/worktrees/fix-login", bytes = 17 * gb, reason = "PR #42 merged")

    private val half = machine(
        "mini-1",
        453,
        listOf(
            DiskUse("Gradle", 129 * gb, true), DiskUse("Worktrees", 126 * gb, true), DiskUse("Android emulators", 29 * gb),
            DiskUse("Claude Code conversations", 20 * gb), DiskUse("Android SDK", 15 * gb), DiskUse("Xcode builds", 5 * gb, true),
            DiskUse("Kotlin/Native", 4 * gb), DiskUse("Rust", 2 * gb),
        ),
        2 to cache, 5 to tree,
    )
    private val free = machine("mini-3", 520, listOf(DiskUse("Gradle", 40 * gb, true)), 6 to cache)
    private val low = machine("mini-4", 61, listOf(DiskUse("Android emulators", 212 * gb), DiskUse("iOS simulators", 188 * gb), DiskUse("Gradle", 38 * gb, true)))
    private val away = low.copy(name = "laptop", online = false)

    private lateinit var koin: KoinApplication

    /** The core module is one object for every test: its instances go with the app that made them. */
    @After
    fun tearDown() {
        rule.endApp(koin)
        AppForeground.set(false)
    }

    private fun show(machines: List<MachineInfo>, theme: ThemeMode, fleet: Snapshot = FakeFleet.snapshot()) {
        koin = koinApplication { modules(FakeServer(fleet.copy(machines = machines)).modules(theme)) }
        rule.activityRule.scenario.onActivity { it.setContent { KoinIsolatedContext(koin) { PooltimeApp() } } }
        rule.waitUntil("the list", 10_000) { rule.onAllNodesWithTag(MACHINES_LINK).fetchSemanticsNodes().isNotEmpty() }
        rule.waitForIdle()
    }

    /** All of the title line is on screen: nothing of it was cut. */
    private fun titleIsWhole(text: String) {
        val out = mutableListOf<TextLayoutResult>()
        rule.onNodeWithText(text, useUnmergedTree = true).assertIsDisplayed().fetchSemanticsNode()
            .config[SemanticsActions.GetTextLayoutResult].action?.invoke(out)
        assertFalse(text, out.single().hasVisualOverflow)
    }

    private fun open(name: String) {
        rule.onNodeWithTag(MACHINES_LINK).performClick()
        rule.waitForIdle()
        rule.onNodeWithTag(MACHINES_SHEET).assertIsDisplayed()
        captureScreenRoboImage("build/outputs/roborazzi/machines/$name.png")
    }

    @Test
    fun a_tap_on_the_count_says_what_takes_the_disk() {
        show(listOf(half, free), ThemeMode.Dark)
        rule.onNodeWithText("Live · 2/2 machines").assertIsDisplayed()
        rule.onAllNodesWithTag(MACHINES_SHEET).assertCountEquals(0)
        open("half")
        rule.onNodeWithText("54%", useUnmergedTree = true).assertIsDisplayed()
        rule.onAllNodesWithText("pooltime clears").assertCountEquals(0)
        detail("mini-1")
        rule.onNodeWithText("453 GB free of 994 GB").assertIsDisplayed()
        rule.onNodeWithText("Gradle\u00A0129\u00A0GB · Worktrees\u00A0126\u00A0GB · Xcode builds\u00A05\u00A0GB").assertIsDisplayed()
        // The one with half its disk free has no lists.
        rule.onNodeWithContentDescription("All machines").performClick()
        detail("mini-3")
        rule.onNodeWithText("520 GB free of 994 GB").assertIsDisplayed()
        rule.onAllNodesWithText("What takes the disk").assertCountEquals(0)
    }

    @Test
    fun a_low_disk_shows_without_a_tap() {
        show(listOf(away, free, low), ThemeMode.Dark)
        captureScreenRoboImage("build/outputs/roborazzi/machines/low-title.png")
        titleIsWhole("Live · 2/3 machines · mini-4 disk low")
        open("low")
        rule.onAllNodesWithText("disk low", useUnmergedTree = true).assertCountEquals(1)
        rule.onNodeWithText("offline").performScrollTo().assertIsDisplayed()
    }

    private fun detail(name: String, picture: String? = null) {
        rule.onNode(hasText(name) and hasClickAction()).performScrollTo().performClick()
        rule.waitForIdle()
        rule.onNodeWithContentDescription("All machines").assertIsDisplayed()
        if (picture != null) captureScreenRoboImage("build/outputs/roborazzi/machines/$picture.png")
    }

    private fun use(kind: String, cores: Double, gbs: Double, session: String? = null, tree: String? = null, name: String? = null, left: Boolean = false, procs: Int = 1) =
        UsageGroup(kind = kind, detail = name, project = "app", worktree = tree, session = session, cores = cores, memBytes = (gbs * gb).toLong(), procs = procs, leftBehind = left)

    private fun MachineInfo.using(cores: Double, load: Double, free: Double, vararg groups: UsageGroup) = copy(
        load = Load(cores = 18, load1 = load, memFree = free, usage = Usage(cores, 60, 0.8, groups.toList())),
        resources = resources.copy(memTotalBytes = 48 * gb),
    )

    private val claude = (1..12).map { use("claude", 0.1, 0.5, "c$it") }.toTypedArray()

    /** Four machines: one short of memory and disk, one with a busy processor, a calm one that restarted, and one away. */
    private fun four(): Pair<List<MachineInfo>, Snapshot> {
        val fleet = FakeFleet.snapshot().let { f ->
            val (a, b) = f.sessions
            f.copy(sessions = listOf(
                a.copy(machine = "mini-2", sessionId = "s1", name = "Checkout: pay by card", state = SessionState.Working),
                b.copy(machine = "mini-2", sessionId = "s2", name = "Fix the login screen", state = SessionState.Working),
                b.copy(machine = "mini-2", sessionId = "s3", name = "Map tiles offline", state = SessionState.Done, status = null, activity = null),
            ))
        }
        val busy = free.copy(name = "mini-2").using(
            17.4, 46.0, 0.17, *claude,
            use("gradle daemon", 4.1, 6.2, "s1", "pay-by-card", procs = 2), use("gradle daemon", 2.6, 4.8, "s2", "login"),
            use("emulator", 2.9, 5.1, "s3", "map-tiles", "Pixel_9"), use("headless chrome", 0.6, 1.2, "gone", "old-search", left = true), use("adb", 0.1, 0.1),
        )
        val short = low.using(5.2, 5.0, 0.07, *claude, use("ios simulator", 1.4, 11.0, name = "iPhone 17"), use("kotlin daemon", 0.9, 7.5, procs = 3))
        val calm = restarted(half.using(3.1, 3.0, 0.66, *claude), 420, 5)
        return listOf(away, calm, busy, short) to fleet
    }

    @Test
    fun a_machine_under_strain_stands_out_and_says_what_uses_it() {
        val (machines, fleet) = four()
        show(machines, ThemeMode.Dark, fleet)
        open("usage")
        // All four on one screen, the one the title names first, then the other under strain.
        val tops = listOf("mini-4", "mini-2", "mini-1", "laptop").map { rule.onNodeWithText(it, useUnmergedTree = true).assertIsDisplayed().getUnclippedBoundsInRoot().top }
        assertEquals(tops.sorted(), tops)
        rule.onNodeWithText("CPU busy", useUnmergedTree = true).assertIsDisplayed()
        rule.onNodeWithText("memory low", useUnmergedTree = true).assertIsDisplayed()
        rule.onNodeWithText("Top CPU: Gradle daemon ×3, 6.7\u00A0cores", useUnmergedTree = true).assertIsDisplayed()
        rule.onNodeWithText("Top memory: iOS simulator iPhone 17, 11\u00A0GB", useUnmergedTree = true).assertIsDisplayed()
        detail("mini-4", "usage-memory")
        rule.onNodeWithText("What uses memory and CPU").assertIsDisplayed()
        // Back goes to the list, not out of the sheet.
        Espresso.pressBack()
        rule.waitForIdle()
        rule.onNodeWithText("Machines").assertIsDisplayed()
        detail("mini-2", "usage-cpu")
        rule.onNodeWithText("97% · 17.4 of 18 cores, more waiting").assertIsDisplayed()
        rule.onNodeWithText("its session is done, still running", useUnmergedTree = true).assertIsDisplayed()
        rule.onNodeWithText("left behind: its session is gone", useUnmergedTree = true).performScrollTo().assertIsDisplayed()
        rule.onNode(hasText("Fix the login screen") and hasClickAction() and hasAnyAncestor(hasTestTag(MACHINES_SHEET))).performScrollTo().performClick()
        rule.waitUntil("the sheet to go", 10_000) { rule.onAllNodesWithTag(MACHINES_SHEET).fetchSemanticsNodes().isEmpty() }
        // Its page, and not the list any more.
        rule.onAllNodesWithText("Fix the login screen").onFirst().assertIsDisplayed()
        rule.onAllNodesWithText("Map tiles offline").assertCountEquals(0)
    }

    private val slow = free.using(9.3, 140.0, 0.61, use("node", 3.1, 2.4)).let { it.copy(load = it.load.copy(starts = Starts(true, 620, "app"))) }

    @Test
    fun a_slow_machine_says_why_on_its_card_and_in_full_on_its_page() {
        show(listOf(half, slow), ThemeMode.Dark)
        open("slow")
        rule.onNodeWithText("slow to respond", useUnmergedTree = true).assertIsDisplayed()
        rule.onNodeWithText("app starts 620 programs a second", useUnmergedTree = true).assertIsDisplayed()
        detail("mini-3", "slow-detail")
        rule.onNodeWithText("app starts 620 programs a second. They queue in macOS, not for cores.").assertIsDisplayed()
        rule.onNodeWithText("52% · 9.3 of 18 cores · load\u00A0140").assertIsDisplayed()
    }

    @Test
    fun more_than_three_sessions_behind_one_thing_unfold() {
        val fleet = FakeFleet.snapshot().let { f -> f.copy(sessions = (1..5).map { f.sessions[0].copy(machine = "mini-3", sessionId = "s$it", name = "Task $it") }) }
        show(listOf(free.using(6.0, 5.0, 0.5, *(1..5).map { use("gradle daemon", 1.0, 1.0, "s$it", "tree-$it") }.toTypedArray())), ThemeMode.Dark, fleet)
        open("usage-many")
        detail("mini-3")
        fun inSheet(text: String) = rule.onAllNodes(hasText(text) and hasClickAction() and hasAnyAncestor(hasTestTag(MACHINES_SHEET)))
        inSheet("Task 3").assertCountEquals(1)
        inSheet("Task 5").assertCountEquals(0)
        inSheet("+ 2 more").onFirst().performScrollTo().performClick()
        inSheet("Task 5").assertCountEquals(1)
        inSheet("+ 2 more").assertCountEquals(0)
    }

    @Test
    @Config(fontScale = 1.8f)
    fun usage_at_a_large_font() {
        val (machines, fleet) = four()
        show(machines, ThemeMode.Light, fleet)
        open("usage-large-font")
        rule.onNodeWithText("mini-2", useUnmergedTree = true).assertIsDisplayed()
        detail("mini-2", "usage-large-font-detail")
        rule.onNodeWithText("83% · 40 of 48 GB").performScrollTo().assertIsDisplayed()
    }

    private fun restarted(m: MachineInfo, minutes: Long, resumed: Int, toCome: Int = 0, vararg failed: NotResumed) =
        m.copy(restart = RestartResult(at = nowMs() - minutes * 60_000L, rebooted = true, downMs = 7 * 60_000L, others = 8, resumed = resumed, toCome = toCome, failed = failed.toList()))

    private val ended = NotResumed("a4-0000-0000-0000-000000000000", "Fix the login flow", "in a turn", "started 3 times, ended each time", "message it to try again")
    private val folderGone = NotResumed("a8-0000-0000-0000-000000000000", "Spike: open a worktree's files without a round trip", "at a question", "its folder is gone", "remove it")

    @Test
    fun a_restart_that_went_well_is_one_quiet_line() {
        show(listOf(restarted(half, 420, 5), restarted(free, 1, 2, 3)), ThemeMode.Dark)
        rule.onNodeWithText("Live · 2/2 machines").assertIsDisplayed()
        open("restart-well")
        rule.onNodeWithText("Restarted 7h ago, down 7m · 5 of 5 sessions resumed · 8 others idle or done").assertIsDisplayed()
        rule.onNodeWithText("Restarted 1m ago, down 7m · 2 of 5 sessions resumed, 3 to come · 8 others idle or done").performScrollTo().assertIsDisplayed()
    }

    /** A machine that says nothing of its disk has the line too. */
    @Test
    fun what_did_not_resume_is_named_and_opens() {
        val gone = NotResumed("b1-0000-0000-0000-000000000000", "In another profile", "in a turn", "its profile is not on this machine any more")
        show(listOf(free, restarted(half.copy(resources = Resources()), 420, 3, 0, ended, folderGone, gone)), ThemeMode.Dark)
        captureScreenRoboImage("build/outputs/roborazzi/machines/restart-trouble-title.png")
        titleIsWhole("Live · 2/2 machines · 3 sessions did not resume")
        open("restart-trouble")
        rule.onNodeWithText("Restarted 7h ago, down 7m · 3 of 6 sessions resumed · 3 did not · 8 others idle or done").assertIsDisplayed()
        rule.onNodeWithText("Was in a turn. Started 3 times, ended each time. Message it to try again.", useUnmergedTree = true).assertIsDisplayed()
        // Its session is not listed: there is nothing to open.
        val label = rule.onNodeWithText(gone.name).fetchSemanticsNode().config[SemanticsActions.OnClick].label
        assertEquals("only its card takes a tap", "Show what uses it", label)
        rule.onNodeWithText(ended.name).performClick()
        rule.waitUntil("the sheet to go", 10_000) { rule.onAllNodesWithTag(MACHINES_SHEET).fetchSemanticsNodes().isEmpty() }
        rule.onNodeWithText("Live · 2/2 machines · 3 sessions did not resume").assertDoesNotExist()
        // Its page, under the name the fleet has for that id, and not the list any more.
        rule.onAllNodesWithText("Investigate why the dashboard", substring = true).onFirst().assertIsDisplayed()
        rule.onAllNodesWithText("Release notes").assertCountEquals(0)
    }

    @Test
    @Config(fontScale = 1.8f)
    fun what_did_not_resume_at_a_large_font() {
        show(listOf(low, restarted(half, 420, 3, 0, ended, folderGone)), ThemeMode.Light)
        captureScreenRoboImage("build/outputs/roborazzi/machines/restart-large-font-title.png")
        titleIsWhole("Live · 2/2 machines · 2 sessions did not resume · mini-4 disk low")
        open("restart-large-font")
    }

    /** The system's font size, so that the sheet's own window has it too. */
    @Test
    @Config(fontScale = 1.8f)
    fun at_a_large_font() {
        show(listOf(half, low), ThemeMode.Light)
        captureScreenRoboImage("build/outputs/roborazzi/machines/large-font-title.png")
        titleIsWhole("Live · 2/2 machines · mini-4 disk low")
        open("large-font")
        rule.onNodeWithText("94%", useUnmergedTree = true).assertIsDisplayed()
        rule.onNodeWithText("mini-4", useUnmergedTree = true).assertIsDisplayed()
    }

    /** The profile chip takes part of the title's room. */
    @Test
    @Config(fontScale = 1.8f)
    fun a_low_disk_beside_the_profile_chip() {
        val fleet = FakeFleet.profiles()
        val chip = low.copy(profiles = fleet.machines.first { it.profiles.size > 1 }.profiles)
        show(listOf(half, chip), ThemeMode.Dark, fleet)
        rule.onNodeWithTag(PROFILE_CHIP).assertIsDisplayed()
        captureScreenRoboImage("build/outputs/roborazzi/machines/chip-title.png")
        titleIsWhole("Live · 2/2 machines · mini-4 disk low")
    }
}
