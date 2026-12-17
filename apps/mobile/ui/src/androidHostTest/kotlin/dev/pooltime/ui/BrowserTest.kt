package dev.pooltime.ui

import android.os.Looper
import androidx.compose.material3.Text
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.ViewModelStore
import androidx.lifecycle.viewmodel.CreationExtras
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.PortInfo
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.tunnel.LocalListener
import dev.pooltime.core.tunnel.LocalListenerFactory
import dev.pooltime.core.tunnel.LocalSocket
import dev.pooltime.core.tunnel.TunnelConnector
import dev.pooltime.core.tunnel.TunnelSession
import dev.pooltime.core.tunnel.TunnelSessionFactory
import dev.pooltime.core.vm.BrowserViewModel
import dev.pooltime.ui.screens.ANOTHER_PORT
import dev.pooltime.ui.screens.BROWSER_PAGE
import dev.pooltime.ui.screens.BrowserContent
import dev.pooltime.ui.screens.PORTS_ROW
import dev.pooltime.ui.screens.PortsRow
import dev.pooltime.ui.theme.PooltimeTheme
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.flowOf
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import kotlin.reflect.KClass

/** The Ports row on a session and the in-app browser it opens, over stand-in listeners. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], qualifiers = "w411dp-h891dp-xxhdpi")
class BrowserTest {
    @get:Rule
    val rule = createComposeRule()

    /** Listeners that never accept: which ports were opened, and which are closed again. */
    private class FakeListeners : LocalListenerFactory {
        val opened = mutableListOf<Int>()
        val closed = mutableListOf<Int>()

        override fun listen(port: Int): LocalListener {
            opened += port
            val done = CompletableDeferred<LocalSocket?>()
            return object : LocalListener {
                override suspend fun accept(): LocalSocket? = done.await()

                override fun close() {
                    closed += port
                    done.complete(null)
                }
            }
        }
    }

    private val listeners = FakeListeners()
    private val sessions = mutableListOf<TunnelSession>()
    private val tunnels = TunnelSessionFactory { machine, _, ports ->
        TunnelSession(machine, ports, TunnelConnector { _, _ -> error("no network in tests") }, listeners, Dispatchers.Unconfined)
            .also { sessions += it }
    }

    private fun snapshot(anyPort: Boolean = false) = Snapshot(
        machines = listOf(MachineInfo(name = "laptop", online = true, capabilities = listOfNotNull("tunnel", "tunnel_any_port".takeIf { anyPort }))),
        sessions = listOf(
            FleetSession(machine = "laptop", sessionId = "s1", ports = listOf(PortInfo(5173, "node"), PortInfo(3000, "node"))),
            FleetSession(machine = "laptop", sessionId = "s2", ports = listOf(PortInfo(8080, "java"))),
        ),
        serverCapabilities = listOf("tunnel"),
    )

    /** Runs the main looper (where the view model works) until [done]. */
    private fun eventually(done: () -> Boolean) {
        val until = System.currentTimeMillis() + 5_000
        while (!done()) {
            check(System.currentTimeMillis() < until) { "timed out" }
            shadowOf(Looper.getMainLooper()).idle()
            Thread.sleep(10)
        }
    }

    private fun browser(port: Int = 5173, snap: Snapshot = snapshot()) =
        BrowserViewModel("laptop", "s1", port, flowOf(snap), tunnels, io = Dispatchers.Unconfined, supported = true)

    @Test
    fun ports_chip_lists_session_ports() {
        rule.setContent { PooltimeTheme(ThemeMode.Light) { PortsRow(snapshot().sessions[0].ports, anyPort = false, onOpen = {}) } }
        rule.onNodeWithTag(PORTS_ROW).assertIsDisplayed()
        rule.onNodeWithText("5173 · node").assertIsDisplayed()
        rule.onNodeWithText("3000 · node").assertIsDisplayed()
    }

    @Test
    fun tapping_a_port_opens_the_browser_at_loopback() {
        rule.setContent {
            PooltimeTheme(ThemeMode.Light) {
                var opened by remember { mutableStateOf<Int?>(null) }
                val port = opened
                if (port == null) {
                    PortsRow(snapshot().sessions[0].ports, anyPort = false, onOpen = { opened = it })
                } else {
                    val vm = remember { browser(port) }
                    val ui by vm.ui.collectAsState()
                    BrowserContent(ui, onBack = {}, onReload = {}, onOpenPort = {}, page = { url, _, m -> Text(url, m) })
                }
            }
        }
        rule.onNodeWithText("5173 · node").performClick()
        rule.waitUntil(5_000) { sessions.isNotEmpty() }
        rule.onNodeWithTag(BROWSER_PAGE).assertIsDisplayed()
        rule.onNodeWithText("http://127.0.0.1:5173/").assertIsDisplayed()
        rule.onNodeWithText("laptop · localhost:5173 via pooltime").assertIsDisplayed()
        // Only the port tapped is forwarded, on the same number.
        assertEquals(listOf(5173), listeners.opened)
        sessions.forEach { it.stop() }
    }

    @Test
    fun another_port_entry_only_with_any_port_capability() {
        var anyPort by mutableStateOf(false)
        rule.setContent { PooltimeTheme(ThemeMode.Light) { PortsRow(snapshot().sessions[0].ports, anyPort = anyPort, onOpen = {}) } }
        rule.onNodeWithTag(ANOTHER_PORT).assertDoesNotExist()
        anyPort = true
        rule.onNodeWithTag(ANOTHER_PORT).assertIsDisplayed()

        // The browser's own entry follows the machine's capability too.
        val without = browser().also { it.session?.stop() }
        val with = browser(snap = snapshot(anyPort = true)).also { it.session?.stop() }
        assertEquals(false, without.ui.value.anyPort)
        assertEquals(true, with.ui.value.anyPort)
    }

    @Test
    fun the_browser_offers_the_machines_other_ports() {
        val opened = mutableListOf<Int>()
        rule.setContent {
            PooltimeTheme(ThemeMode.Light) {
                val vm = remember { browser() }
                val ui by vm.ui.collectAsState()
                BrowserContent(ui, onBack = {}, onReload = {}, onOpenPort = { opened += it }, page = { url, _, m -> Text(url, m) })
            }
        }
        rule.waitUntil(5_000) { sessions.isNotEmpty() }
        rule.onNodeWithContentDescription("More").performClick()
        rule.onNodeWithText("Open 3000 · node").assertIsDisplayed()
        rule.onNodeWithText("Open 8080 · java").performClick()
        assertEquals(listOf(8080), opened)
        // Not "another port": this machine doesn't allow any port.
        rule.onNodeWithTag(ANOTHER_PORT).assertDoesNotExist()
        sessions.forEach { it.stop() }
    }

    @Test
    fun closing_the_browser_stops_the_tunnels() {
        val store = ViewModelStore()
        val factory = object : ViewModelProvider.Factory {
            @Suppress("UNCHECKED_CAST")
            override fun <T : androidx.lifecycle.ViewModel> create(modelClass: KClass<T>, extras: CreationExtras): T = browser() as T
        }
        val vm = ViewModelProvider.create(store, factory)[BrowserViewModel::class]
        eventually { vm.ui.value.ready }
        val session = vm.session!!
        vm.openPort(3000)
        eventually { listeners.opened.size == 2 }
        store.clear()
        assertTrue(session.isStopped)
        eventually { listeners.closed.size == 2 }
        assertEquals(listeners.opened.sorted(), listeners.closed.sorted())
    }
}
