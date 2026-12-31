package dev.pooltime.ui

import androidx.compose.material3.Surface
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.compose.ui.unit.Density
import com.github.takahirom.roborazzi.captureRoboImage
import dev.pooltime.core.media.TooLarge
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.transcript.FileKind
import dev.pooltime.core.update.ApkFile
import dev.pooltime.core.update.ApkVerdict
import dev.pooltime.core.update.AppFileUi
import dev.pooltime.core.update.AppPackage
import dev.pooltime.core.vm.FileUi
import dev.pooltime.ui.screens.AppFile
import dev.pooltime.ui.screens.OtherFile
import dev.pooltime.ui.theme.PooltimeTheme
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.ParameterizedRobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/** An APK from a chat, in each state: what it says, the one thing to do, and nothing to install unless it may be. */
@RunWith(ParameterizedRobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h560dp-xxhdpi")
class AppFileTest(private val name: String, private val fontScale: Float) {
    @get:Rule
    val rule = createComposeRule()

    private object NoFile : ApkFile {
        override val name = "1.apk"
        override val path = "/cache/updates/1.apk"
        override val size = 47L shl 20
        override fun append(bytes: ByteArray) = Unit
        override fun delete() = Unit
    }

    private val mine = AppPackage("dev.pooltime.app", "pooltime", "1.86.0 (a11ce55)", 1_086_000, setOf("k"))
    private val next = mine.copy(version = "1.87.0 (b24ce4b)", code = 1_087_000)

    private class Case(val says: List<String>, val tap: String?, val allowed: Boolean = true, val ui: AppFileUi)

    private fun got(v: ApkVerdict) = AppFileUi.Downloaded(NoFile, v)

    private val cases = mapOf(
        "found" to Case(listOf("Android app · 47 MB"), "Download and install", ui = AppFileUi.Found(47L shl 20)),
        "downloading" to Case(listOf("18 of 47 MB"), "Cancel", ui = AppFileUi.Downloading(18L shl 20, 47L shl 20)),
        "stopped" to Case(
            listOf("Stopped at 18 of 47 MB", "Server not reachable: is the phone on the same network or VPN as the fleet server?"), "Go on",
            ui = AppFileUi.Stopped(18L shl 20, 47L shl 20, "Server not reachable: is the phone on the same network or VPN as the fleet server?"),
        ),
        "permission" to Case(listOf("pooltime 1.87.0 (b24ce4b)"), "Open the setting", allowed = false, ui = got(ApkVerdict.Update(next))),
        "ready" to Case(listOf("pooltime 1.87.0 (b24ce4b)", "You have 1.86.0 (a11ce55)."), "Install", ui = got(ApkVerdict.Update(next))),
        "ready-same-number" to Case(
            listOf("You have 1.86.0 (a11ce55): the same version, another build."), "Install",
            ui = got(ApkVerdict.Update(mine.copy(version = "1.86.0 (b24ce4b)"))),
        ),
        "same" to Case(listOf("You have this build."), null, ui = got(ApkVerdict.Same(mine))),
        "older" to Case(
            listOf("Older than yours, 1.86.0 (a11ce55). Android can't put an older version over a newer one."), null,
            ui = got(ApkVerdict.Older(mine.copy(version = "1.85.0 (c0ffee1)", code = 1_085_000))),
        ),
        "other-key" to Case(
            listOf("Signed with another key than your pooltime, so it can't update it. Installing it by hand means removing pooltime first: you'd be signed out."),
            "Save to Downloads", ui = got(ApkVerdict.OtherKey(next)),
        ),
        "other-app" to Case(
            listOf("Notes 7.2", "Another app. Only pooltime's own updates install from here."), "Save to Downloads",
            ui = got(ApkVerdict.OtherApp(AppPackage("com.example.notes", "Notes", "7.2", 7, setOf("k")))),
        ),
        "damaged" to Case(listOf("Not a working Android app"), "Download again", ui = got(ApkVerdict.Damaged)),
        "too-large" to Case(listOf("Android app · 312 MB", "Too large to open here: the limit is 200 MB."), null, ui = AppFileUi.TooBig(TooLarge(312, 200))),
        "too-large-older-machine" to Case(
            listOf("Too large to open here: the limit is 25 MB. Update pooltime on its machine: newer ones send larger apps."), null,
            ui = AppFileUi.TooBig(TooLarge(47, 25)),
        ),
    )

    private fun show(content: @Composable () -> Unit) = rule.setContent {
        CompositionLocalProvider(LocalDensity provides Density(LocalDensity.current.density, fontScale)) {
            PooltimeTheme(ThemeMode.Light) { Surface(color = androidx.compose.material3.MaterialTheme.colorScheme.background) { content() } }
        }
    }

    private fun shot() = rule.onRoot().captureRoboImage("build/outputs/roborazzi/apk-$name-$fontScale.png")

    @Test
    fun eachStateSaysWhatItIsAndOffersOnlyWhatMayBeDone() {
        if (name == "zip") return aFileTheAppCantShowIsSavedFirst()
        val c = cases.getValue(name)
        val taps = ArrayList<String>()
        show {
            AppFile(
                c.ui, mine, c.allowed,
                onDownload = { taps += "Download and install|Go on" }, onCancel = { taps += "Cancel" }, onAgain = { taps += "Download again" },
                onSetting = { taps += "Open the setting" }, onInstall = { taps += "Install" }, onSave = { taps += "Save to Downloads" },
            )
        }
        c.says.forEach { rule.onNodeWithText(it).assertIsDisplayed() }
        shot()
        c.tap?.let {
            rule.onNodeWithText(it).assertIsDisplayed().performClick()
            assertEquals(1, taps.size)
            assert(it in taps[0].split('|')) { "$it did ${taps[0]}" }
        }
        // Installing is offered for the app's own update alone.
        val installs = rule.onAllNodesWithText("Install").fetchSemanticsNodes().size
        assertEquals(if (name.startsWith("ready")) 1 else 0, installs)
    }

    private fun aFileTheAppCantShowIsSavedFirst() {
        var saved = 0
        show { OtherFile(FileUi.Loaded(FileKind.Binary, ByteArray(3_200_000)), "/a/build.zip", canText = false, onText = {}, onSave = { saved++ }, onOpenWith = {}, onShare = {}) }
        rule.onNodeWithText("A file this app can't show · 3.0 MB").assertIsDisplayed()
        rule.onNodeWithText("Open with…").assertIsDisplayed()
        rule.onNodeWithText("Share").assertIsDisplayed()
        shot()
        rule.onNodeWithText("Save to Downloads").performClick()
        assertEquals(1, saved)
    }

    companion object {
        @JvmStatic
        @ParameterizedRobolectricTestRunner.Parameters(name = "{0} at {1}")
        fun all(): List<Array<Any>> = listOf(
            "found", "downloading", "stopped", "permission", "ready", "ready-same-number", "same", "older", "other-key", "other-app", "damaged", "too-large", "too-large-older-machine", "zip",
        ).flatMap { listOf(arrayOf<Any>(it, 1f), arrayOf<Any>(it, 2f)) }
    }
}
