package dev.pooltime.ui

import androidx.activity.ComponentActivity
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.lifecycle.Lifecycle
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.update.ApkFile
import dev.pooltime.core.update.AppDownloads
import dev.pooltime.core.update.AppPackage
import dev.pooltime.core.update.AppPackages
import dev.pooltime.core.vm.AppFileViewModel
import dev.pooltime.ui.platform.AppInstaller
import dev.pooltime.ui.screens.AppFileScreen
import dev.pooltime.ui.theme.PooltimeTheme
import io.ktor.client.engine.mock.MockEngine
import io.ktor.client.engine.mock.respond
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.koin.compose.KoinApplicationPreview
import org.koin.core.module.dsl.viewModel
import org.koin.dsl.module
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/** When Android's installer opens: once by itself after the download or the setting, only for an update. */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h891dp-xxhdpi")
class AppInstallTest {
    @get:Rule
    val rule = createAndroidComposeRule<ComponentActivity>()

    private val mine = AppPackage("dev.pooltime.app", "pooltime", "1.86.0 (a11ce55)", 1_086_000, setOf("key"))

    private class Installer(var may: Boolean) : AppInstaller {
        val opened = ArrayList<String>()
        var asked = 0
        override fun allowed() = may
        override fun openSetting() {
            asked++
        }

        override fun install(path: String): Boolean = opened.add(path)
    }

    private inner class Packages(val says: AppPackage) : AppPackages {
        override val installed = mine
        private var bytes = 0L
        private val file = object : ApkFile {
            override val name = "1.apk"
            override val path = "/cache/updates/1.apk"
            override val size get() = bytes
            override fun append(bytes: ByteArray) {
                this@Packages.bytes += bytes.size
            }

            override fun delete() = Unit
        }

        override fun start() = file
        override fun kept(name: String) = file
        override fun clear(name: String?) = Unit
        override fun read(file: ApkFile) = says
        override fun isInstalled(file: ApkFile) = false
    }

    private fun show(installer: Installer, says: AppPackage) {
        val engine = MockEngine { req ->
            respond(ByteArray(req.url.parameters["len"]!!.toInt()), HttpStatusCode.OK, headersOf(FleetApi.FILE_SIZE_HEADER, "9"))
        }
        val store = CredentialStore(MemoryStore()).apply { save(Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_t", "phone", "view")) }
        val downloads = AppDownloads(ConnectionRepository(store) { s, _, t -> FleetApi(engine, s, t) }, Packages(says), CoroutineScope(Dispatchers.Main))
        val module = module { viewModel { p -> AppFileViewModel(p[0], p[1], p[2], p.values.getOrNull(3) as String?, downloads) } }
        rule.setContent {
            KoinApplicationPreview(application = { modules(module) }) {
                PooltimeTheme(ThemeMode.Light) { AppFileScreen("mini-1", "/r/app.apk", "s1", installer) {} }
            }
        }
        waitFor("Download and install")
        rule.onNodeWithText("Download and install").performClick()
    }

    private fun waitFor(text: String) = rule.waitUntil(10_000) { rule.onAllNodes(androidx.compose.ui.test.hasText(text)).fetchSemanticsNodes().isNotEmpty() }

    private fun waitOpened(i: Installer, times: Int) = rule.waitUntil(10_000) {
        // Lets the main thread run: the download goes on there.
        rule.waitForIdle()
        i.opened.size == times
    }

    private fun awayAndBack() {
        rule.activityRule.scenario.moveToState(Lifecycle.State.STARTED)
        rule.activityRule.scenario.moveToState(Lifecycle.State.RESUMED)
        rule.waitForIdle()
    }

    private val next = mine.copy(version = "1.87.0 (b24ce4b)", code = 1_087_000)

    @Test
    fun afterTheDownloadItOpensOnceAndThenOnlyOnATap() {
        val i = Installer(may = true)
        show(i, next)
        waitOpened(i, 1)
        // Dismissed: back on the screen it stays closed.
        awayAndBack()
        assertEquals(listOf("/cache/updates/1.apk"), i.opened)
        rule.onNodeWithText("Install").performClick()
        waitOpened(i, 2)
    }

    @Test
    fun withoutTheSettingItWaitsForItAndThenGoesOn() {
        val i = Installer(may = false)
        show(i, next)
        waitFor("Open the setting")
        rule.onNodeWithText("Open the setting").performClick()
        // Back without switching it on: nothing opens.
        awayAndBack()
        rule.onNodeWithText("Open the setting").assertIsDisplayed()
        assertEquals(1 to 0, i.asked to i.opened.size)
        i.may = true
        awayAndBack()
        waitOpened(i, 1)
        awayAndBack()
        assertEquals(1, i.opened.size)
    }

    @Test
    fun oneSignedWithAnotherKeyNeverReachesTheInstaller() {
        val i = Installer(may = true)
        show(i, next.copy(signers = setOf("other")))
        waitFor("Save to Downloads")
        awayAndBack()
        assertEquals(emptyList<String>(), i.opened)
    }
}
