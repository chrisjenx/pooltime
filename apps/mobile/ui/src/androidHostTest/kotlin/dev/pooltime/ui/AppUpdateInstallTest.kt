package dev.pooltime.ui

import androidx.activity.ComponentActivity
import androidx.compose.foundation.layout.Column
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.lifecycle.Lifecycle
import com.github.takahirom.roborazzi.captureRoboImage
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.UpdateProblem
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsState
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.store.Preferences
import dev.pooltime.core.update.ApkFile
import dev.pooltime.core.update.AppPackage
import dev.pooltime.core.update.AppPackages
import dev.pooltime.core.update.AppUpdate
import dev.pooltime.ui.components.APP_UPDATE_BAR
import dev.pooltime.ui.components.AppUpdateBar
import dev.pooltime.ui.components.UPDATE_BAR
import dev.pooltime.ui.components.rememberAppUpdate
import dev.pooltime.ui.platform.AppInstaller
import dev.pooltime.ui.screens.SessionsScreen
import dev.pooltime.ui.theme.PooltimeTheme
import io.ktor.client.engine.mock.MockEngine
import io.ktor.client.engine.mock.respond
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.koin.compose.KoinApplicationPreview
import org.koin.dsl.module
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/** When Android's installer opens for the app's own update: once for each tap, and only on the screen it was tapped on. */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h891dp-xxhdpi")
class AppUpdateInstallTest {
    @get:Rule
    val rule = createAndroidComposeRule<ComponentActivity>()

    private val mine = AppPackage("dev.pooltime.app", "pooltime", "1.89.0", 1_089_000, setOf("key"))

    private class Installer(var may: Boolean, val opens: Boolean = true) : AppInstaller {
        var opened = 0
        var asked = 0
        override fun allowed() = may
        override fun openSetting() {
            asked++
        }

        override fun install(path: String): Boolean {
            opened++
            return opens
        }
    }

    private inner class Packages : AppPackages {
        override val installed = mine
        private var bytes = 0L
        private val file = object : ApkFile {
            override val name = "1.apk"
            override val path = "/cache/updates-own/1.apk"
            override val size get() = bytes
            override fun append(bytes: ByteArray) {
                this@Packages.bytes += bytes.size
            }

            override fun delete() {
                bytes = 0
            }
        }

        override fun start() = file
        override fun kept(name: String) = file
        override fun clear(name: String?) = Unit
        override fun read(file: ApkFile) = mine.copy(version = "1.90.0", code = 1_090_000)
        override fun isInstalled(file: ApkFile) = false
    }

    private fun updater(): AppUpdate {
        val engine = MockEngine { req ->
            val len = req.url.parameters["len"]
            if (len == null) {
                respond("""{"app":{"version":"1.90.0","code":1090000,"size":9,"signer":"key"}}""", HttpStatusCode.OK, headersOf("content-type", "application/json"))
            } else {
                respond(ByteArray(len.toInt()), HttpStatusCode.OK, headersOf(FleetApi.FILE_SIZE_HEADER, "9"))
            }
        }
        val store = MemoryStore()
        val creds = CredentialStore(store).apply { save(Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "view")) }
        return AppUpdate(
            ConnectionRepository(creds) { s, _, t -> FleetApi(engine, s, t) }, Preferences(store), Packages(),
            MutableStateFlow(SessionsState(link = Link.Live)), CoroutineScope(Dispatchers.Main),
        )
    }

    private fun show(installer: Installer) {
        val update = updater()
        rule.setContent {
            KoinApplicationPreview(application = { modules(module { single { update } }) }) {
                PooltimeTheme(ThemeMode.Light) { Column { rememberAppUpdate(installer)?.let { AppUpdateBar(it) } } }
            }
        }
        waitFor("Update")
        rule.onNodeWithText("Update").performClick()
    }

    private fun waitFor(text: String) = rule.waitUntil(10_000) {
        rule.waitForIdle()
        rule.onAllNodes(hasText(text)).fetchSemanticsNodes().isNotEmpty()
    }

    private fun awayAndBack() {
        rule.activityRule.scenario.moveToState(Lifecycle.State.STARTED)
        rule.activityRule.scenario.moveToState(Lifecycle.State.RESUMED)
        rule.waitForIdle()
    }

    /** Under a failed update of a machine, which is another matter, and with a session open beside the list. */
    @Test
    @Config(qualifiers = "w360dp-h740dp-xxhdpi")
    fun overTheListUnderTheOtherBars() {
        val update = updater()
        rule.waitUntil(10_000) { rule.waitForIdle(); update.ui.value != null }
        // Waits for Android's switch, as the test device has it off.
        update.update()
        val failed = UpdateProblem("mini-2", "1.90.0", title = "mini-2: update to 1.90.0 failed", body = "Still on 1.89.0.")
        rule.setContent {
            KoinApplicationPreview(application = { modules(FakeFleet.module(FakeFleet.snapshot().copy(updateProblem = failed)), module { single { update } }) }) {
                PooltimeTheme(ThemeMode.Light) { SessionsScreen(selectedId = "b1", onOpen = {}, onNew = {}, onSettings = {}) }
            }
        }
        rule.onNodeWithText("Open the setting").assertIsDisplayed()
        rule.onRoot().captureRoboImage("build/outputs/roborazzi/app-update/list.png")
        val top = { tag: String -> rule.onNodeWithTag(tag).fetchSemanticsNode().boundsInRoot.top }
        assertTrue(top(UPDATE_BAR) < top(APP_UPDATE_BAR))
    }

    @Test
    fun aTapOpensItOnceAndAfterCancelItIsOfferedAgain() {
        val i = Installer(may = true)
        show(i)
        waitFor("pooltime 1.90.0 is ready")
        assertEquals(1, i.opened)
        awayAndBack()
        assertEquals(1, i.opened)
        rule.onNodeWithText("Update").performClick()
        rule.waitUntil(10_000) { rule.waitForIdle(); i.opened == 2 }
    }

    @Test
    fun theSwitchIsAskedForAndThenItGoesOnByItselfOnce() {
        val i = Installer(may = false)
        show(i)
        waitFor("Open the setting")
        rule.onNodeWithText("Open the setting").performClick()
        // Back without it: it still asks, and nothing opens.
        awayAndBack()
        rule.onNodeWithText("Open the setting").assertIsDisplayed()
        assertEquals(1 to 0, i.asked to i.opened)
        rule.onNodeWithText("Open the setting").performClick()
        i.may = true
        awayAndBack()
        rule.waitUntil(10_000) { rule.waitForIdle(); i.opened == 1 }
        awayAndBack()
        assertEquals(1, i.opened)
    }

    @Test
    fun anInstallerThatDoesNotOpenIsSaid() {
        show(Installer(may = true, opens = false))
        waitFor("Android's installer didn't open")
        rule.onNodeWithText("Try again").assertIsDisplayed()
    }
}
