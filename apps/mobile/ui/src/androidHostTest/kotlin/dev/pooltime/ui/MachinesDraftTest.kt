package dev.pooltime.ui

import androidx.activity.compose.setContent
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import com.github.takahirom.roborazzi.captureScreenRoboImage
import dev.pooltime.core.notify.AppForeground
import dev.pooltime.core.proto.*
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.util.nowMs
import dev.pooltime.ui.screens.*
import org.junit.After
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.koin.compose.KoinIsolatedContext
import org.koin.core.KoinApplication
import org.koin.dsl.koinApplication
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w384dp-h832dp-xxhdpi")
class MachinesDraftTest {
    @get:Rule
    val rule = createAndroidComposeRule<androidx.activity.ComponentActivity>()
    private val gb = 1L shl 30
    private lateinit var koin: KoinApplication

    @After fun tearDown() { koin.close(); AppForeground.set(false); draft = ""; draftRestart = emptyMap() }

    private fun g(kind: String, cores: Double, mem: Double, project: String? = "shop", tree: String? = null, session: String? = null, detail: String? = null, warning: String? = null, left: Boolean = false, procs: Int = 1) =
        UsageGroup(kind = kind, cores = cores, memBytes = (mem * gb).toLong(), project = project, worktree = tree, session = session, detail = detail, warning = warning, leftBehind = left, procs = procs)

    private fun s(id: String, name: String, machine: String, state: SessionState = SessionState.Working) =
        FleetSession(machine = machine, sessionId = id, jobId = id, name = name, project = "shop", state = state, startedAt = nowMs() - 3_600_000)

    private val sessions = listOf(s("a1", "Checkout: pay by card", "mini-2"), s("a2", "Fix the login screen", "mini-2"), s("a3", "Map tiles offline", "mini-2", SessionState.Done), s("a4", "Nightly report", "mini-1"), s("a5", "Look at the start screen", "mini-3"), s("a6", "Update the libraries", "mini-3"))

    private fun m(name: String, cores: Int, load: Double, free: Double, total: Int, diskFree: Long, uses: List<DiskUse>, usage: Usage?, pressure: Boolean = false, cleaned: List<Cleanup> = emptyList()) =
        MachineInfo(name = name, online = true, load = Load(cores = cores, load1 = load, memFree = free, memPressure = pressure, usage = usage),
            resources = Resources(diskFreeBytes = diskFree * gb, diskTotalBytes = 994 * gb, memTotalBytes = total * gb, diskUse = uses, cleaned = cleaned))

    private val uses = listOf(DiskUse("Gradle", 129 * gb, true), DiskUse("Worktrees", 126 * gb, true), DiskUse("Android emulators", 29 * gb), DiskUse("Claude Code conversations", 20 * gb), DiskUse("Android SDK", 15 * gb))
    private val clean = listOf(Cleanup(at = nowMs() - 7_200_000, path = "~/.gradle/caches/build-cache-1", bytes = 21 * gb, reason = "not used for 3 days"))
    private val claude = (1..15).map { g("claude", 0.12, 0.45, session = "c$it") }

    private val machines = listOf(
        m("mini-1", 18, 3.0, 0.66, 48, 453, uses, Usage(3.1, 60, 0.6, claude.take(6) + g("node", 1.2, 0.9, session = "a4") + g("Python", 0.2, 0.3)), cleaned = clean),
        m("mini-2", 18, 46.1, 0.17, 48, 461, uses, Usage(17.4, 60, 1.3, claude +
            g("gradle daemon", 4.1, 6.2, tree = "pay-by-card", procs = 2, session = "a1") + g("gradle daemon", 2.6, 4.8, tree = "login", procs = 1, session = "a2") +
            g("rust build", 3.4, 2.1, project = "tools", tree = "parser", session = "a2") +
            g("emulator", 2.9, 5.1, tree = "map-tiles", session = "a3", detail = "Pixel_9") +
            g("gradle tests", 1.1, 2.4, tree = "pay-by-card", session = "a1") +
            g("headless chrome", 0.6, 1.2, tree = "old-search", session = "zz", left = true) +
            g("zsh", 0.2, 0.1, session = "a1") + g("node", 0.3, 0.5, session = "a2") + g("adb", 0.1, 0.1)), cleaned = clean),
        m("mini-3", 18, 5.0, 0.07, 48, 61, listOf(DiskUse("Android emulators", 212 * gb), DiskUse("iOS simulators", 188 * gb), DiskUse("Gradle", 38 * gb, true)),
            Usage(5.2, 60, 0.8, claude.take(9) + g("ios simulator", 1.4, 11.0, session = "a5", detail = "iPhone 17") + g("kotlin daemon", 0.9, 7.5, procs = 3) + g("gradle daemon", 0.7, 9.0, procs = 2, session = "a6")), pressure = true),
        MachineInfo(name = "laptop", online = false),
    )

    private fun shot(d: String, name: String, theme: ThemeMode = ThemeMode.Dark, detail: String? = null) {
        draft = d
        draftRestart = mapOf("mini-1" to "Restarted 7h ago, down 7m · 5 of 5 sessions resumed · 8 others idle or done")
        koin = koinApplication { modules(FakeServer(FakeFleet.snapshot().copy(machines = machines, sessions = sessions)).modules(theme)) }
        rule.activityRule.scenario.onActivity { it.setContent { KoinIsolatedContext(koin) { PooltimeApp() } } }
        rule.waitUntil("the list", 10_000) { rule.onAllNodesWithTag(MACHINES_LINK).fetchSemanticsNodes().isNotEmpty() }
        rule.waitForIdle()
        rule.onNodeWithTag(MACHINES_LINK).performClick()
        rule.waitForIdle()
        if (detail != null) { rule.onAllNodesWithText(detail).onLast().performScrollTo().performClick(); rule.waitForIdle() }
        captureScreenRoboImage("build/outputs/roborazzi/draft/$name.png")
    }

    @Test fun today() = shot("", "today")
    @Test fun nothing() { koin = koinApplication {} }
    @Test fun a() = shot("A", "a")
    @Test fun b() = shot("B", "b")
    @Test fun c() = shot("C", "c")
    @Test fun aLight() = shot("B", "b-light", ThemeMode.Light)
    @Test fun detail2() = shot("A", "detail-mini-2", detail = "mini-2")
    @Test fun detail3() = shot("A", "detail-mini-3", detail = "mini-3")
    @Test @Config(fontScale = 1.8f) fun aLarge() = shot("A", "a-large")
    @Test @Config(fontScale = 1.8f) fun bLarge() = shot("B", "b-large")
    @Test @Config(fontScale = 1.8f) fun detailLarge() = shot("A", "detail-large", detail = "mini-2")
}
