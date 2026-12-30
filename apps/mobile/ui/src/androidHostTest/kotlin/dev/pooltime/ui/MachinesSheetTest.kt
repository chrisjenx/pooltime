package dev.pooltime.ui

import androidx.activity.compose.setContent
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.text.TextLayoutResult
import com.github.takahirom.roborazzi.captureScreenRoboImage
import dev.pooltime.core.notify.AppForeground
import dev.pooltime.core.proto.Cleanup
import dev.pooltime.core.proto.DiskUse
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.NotResumed
import dev.pooltime.core.proto.Resources
import dev.pooltime.core.proto.RestartResult
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.util.nowMs
import dev.pooltime.ui.screens.MACHINES_LINK
import dev.pooltime.ui.screens.MACHINES_SHEET
import dev.pooltime.ui.screens.PROFILE_CHIP
import org.junit.After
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
        koin.close()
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
        rule.onNodeWithText("46% free").assertIsDisplayed()
        rule.onNodeWithText("453 GB free of 994 GB").assertIsDisplayed()
        rule.onNodeWithText("Gradle\u00A0129\u00A0GB · Worktrees\u00A0126\u00A0GB · Xcode builds\u00A05\u00A0GB").assertIsDisplayed()
        // The one with half its disk free has no lists.
        rule.onNodeWithText("52% free").performScrollTo().assertIsDisplayed()
        rule.onAllNodesWithText("pooltime clears").assertCountEquals(1)
    }

    @Test
    fun a_low_disk_shows_without_a_tap() {
        show(listOf(away, free, low), ThemeMode.Dark)
        captureScreenRoboImage("build/outputs/roborazzi/machines/low-title.png")
        titleIsWhole("Live · 2/3 machines · mini-4 disk low")
        open("low")
        rule.onAllNodesWithText("disk low").assertCountEquals(1)
        rule.onNodeWithText("offline").performScrollTo().assertIsDisplayed()
    }

    private fun restarted(m: MachineInfo, minutes: Long, resumed: Int, toCome: Int = 0, vararg failed: NotResumed) =
        m.copy(restart = RestartResult(at = nowMs() - minutes * 60_000L, rebooted = true, resumed = resumed, toCome = toCome, failed = failed.toList()))

    private val ended = NotResumed("a4-0000-0000-0000-000000000000", "Fix the login flow", "started 3 times, ended each time", "message it to try again")
    private val folderGone = NotResumed("a8-0000-0000-0000-000000000000", "Spike: open a worktree's files without a round trip", "its folder is gone", "remove it")

    @Test
    fun restart_today() { show(listOf(half, free), ThemeMode.Dark); captureScreenRoboImage("build/outputs/roborazzi/machines/restart-today-title.png"); open("restart-today") }

    @Test
    fun restart_well() { show(listOf(restarted(half, 420, 5), free), ThemeMode.Dark); captureScreenRoboImage("build/outputs/roborazzi/machines/restart-well-title.png"); open("restart-well") }

    @Test
    fun restart_starting() { show(listOf(restarted(half, 1, 2, 3), free), ThemeMode.Dark); open("restart-starting") }

    @Test
    fun restart_trouble() { show(listOf(free, restarted(half, 420, 3, 0, ended, folderGone)), ThemeMode.Dark); captureScreenRoboImage("build/outputs/roborazzi/machines/restart-trouble-title.png"); open("restart-trouble") }

    /** The system's font size, so that the sheet's own window has it too. */
    @Test
    @Config(fontScale = 1.8f)
    fun at_a_large_font() {
        show(listOf(half, low), ThemeMode.Light)
        captureScreenRoboImage("build/outputs/roborazzi/machines/large-font-title.png")
        titleIsWhole("Live · 2/2 machines · mini-4 disk low")
        open("large-font")
        rule.onNodeWithText("6% free").assertIsDisplayed()
        rule.onNodeWithText("mini-4").assertIsDisplayed()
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
