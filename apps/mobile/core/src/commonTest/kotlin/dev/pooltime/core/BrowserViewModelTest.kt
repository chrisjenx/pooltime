package dev.pooltime.core

import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.PortInfo
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.store.Preferences
import dev.pooltime.core.tunnel.BrowserWebData
import dev.pooltime.core.tunnel.LocalListener
import dev.pooltime.core.tunnel.LocalListenerFactory
import dev.pooltime.core.tunnel.LocalSocket
import dev.pooltime.core.tunnel.TunnelConnector
import dev.pooltime.core.tunnel.TunnelLink
import dev.pooltime.core.tunnel.TunnelSession
import dev.pooltime.core.tunnel.TunnelSessionFactory
import dev.pooltime.core.vm.BrowserViewModel
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.flowOf
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/** The browser screen's tunnels: which ports it forwards, and how it asks for each. */
@OptIn(ExperimentalCoroutinesApi::class)
class BrowserViewModelTest {
    @AfterTest
    fun tearDown() = Dispatchers.resetMain()

    /** Listeners the test connects to by hand; what is listening now, and every listen. */
    private class Listeners : LocalListenerFactory {
        val listening = mutableMapOf<Int, Channel<LocalSocket>>()
        val opened = mutableListOf<Int>()

        override fun listen(port: Int): LocalListener {
            val ch = Channel<LocalSocket>(Channel.UNLIMITED)
            listening[port] = ch
            opened += port
            return object : LocalListener {
                override suspend fun accept(): LocalSocket? = ch.receiveCatching().getOrNull()

                override fun close() {
                    ch.close()
                    if (listening[port] === ch) listening.remove(port)
                }
            }
        }

        /** A browser connection to [port] that sends nothing and ends. */
        fun connect(port: Int) {
            listening.getValue(port).trySend(object : LocalSocket {
                override suspend fun read(buf: ByteArray): Int = -1

                override suspend fun write(bytes: ByteArray) {}

                override suspend fun finish() {}

                override fun close() {}
            })
        }
    }

    /** Every tunnel asked for: the port, and whether with `any_port`. */
    private val asked = mutableListOf<Pair<Int, Boolean>>()
    private val listeners = Listeners()

    private fun tunnels(d: CoroutineDispatcher) = TunnelSessionFactory { machine, _, ports ->
        TunnelSession(machine, ports, TunnelConnector { port, anyPort ->
            asked += port to anyPort
            object : TunnelLink {
                override suspend fun receive(): ByteArray? = null

                override suspend fun send(bytes: ByteArray) {}

                override val closeReason: String? = null

                override suspend fun close() {}
            }
        }, listeners, d)
    }

    private val snapshot = Snapshot(
        machines = listOf(MachineInfo(name = "laptop", online = true, capabilities = listOf("tunnel", "tunnel_any_port"))),
        sessions = listOf(
            FleetSession(machine = "laptop", sessionId = "s1", ports = listOf(PortInfo(5173, "node"))),
            FleetSession(machine = "laptop", sessionId = "s2", ports = listOf(PortInfo(3000, "node"))),
        ),
        serverCapabilities = listOf("tunnel"),
    )

    private fun TestScope.browser(): BrowserViewModel {
        val d = StandardTestDispatcher(testScheduler)
        Dispatchers.setMain(d)
        return BrowserViewModel("laptop", "s1", 5173, flowOf(snapshot), tunnels(d), io = d, supported = true)
    }

    @Test
    fun opening_another_machines_page_clears_the_browser_first() = runTest {
        val d = StandardTestDispatcher(testScheduler)
        Dispatchers.setMain(d)
        val web = BrowserWebData(Preferences(MemoryStore())).apply { cleared("mini") }
        fun open() = BrowserViewModel("laptop", "s1", 5173, flowOf(snapshot), tunnels(d), io = d, supported = true, webData = web)
        val first = open()
        advanceUntilIdle()
        assertTrue(first.ui.value.clearWebData, "mini's cookies must not reach laptop's pages")
        first.webDataCleared()
        assertFalse(first.ui.value.clearWebData)
        first.session?.stop()
        // laptop again: its own cookies stay.
        val again = open()
        advanceUntilIdle()
        assertFalse(again.ui.value.clearWebData)
        again.session?.stop()
        advanceUntilIdle()
    }

    @Test
    fun only_the_opened_port_is_forwarded() = runTest {
        val vm = browser()
        advanceUntilIdle()
        // Not every port of the machine's sessions: the one opened.
        assertEquals(listOf(5173), listeners.opened)
        assertTrue(vm.ui.value.ready)
        // The others are offered, and open without `any_port`.
        assertEquals(listOf(3000), vm.ui.value.otherPorts.map { it.port })
        vm.openPort(3000)
        advanceUntilIdle()
        assertEquals(setOf(5173, 3000), listeners.listening.keys)
        assertEquals(emptyList(), vm.ui.value.otherPorts)
        listeners.connect(5173)
        listeners.connect(3000)
        advanceUntilIdle()
        assertEquals(setOf(5173 to false, 3000 to false), asked.toSet())
        vm.session?.stop()
        advanceUntilIdle()
    }

    @Test
    fun another_port_stays_any_port_after_a_background_restart() = runTest {
        val vm = browser()
        advanceUntilIdle()
        vm.openPort(9000)
        advanceUntilIdle()
        listeners.connect(9000)
        advanceUntilIdle()
        assertEquals(listOf(9000 to true), asked)
        // Ten minutes in the background: the tunnels stop.
        vm.background()
        advanceTimeBy(BrowserViewModel.BACKGROUND_LIMIT + 1)
        runCurrent()
        assertTrue(vm.ui.value.paused)
        assertEquals(emptyMap(), listeners.listening)
        // Back: the same ports, asked for the same way.
        vm.foreground()
        advanceUntilIdle()
        assertEquals(setOf(5173, 9000), listeners.listening.keys)
        listeners.connect(9000)
        advanceUntilIdle()
        assertEquals(listOf(9000 to true, 9000 to true), asked)
        vm.session?.stop()
        advanceUntilIdle()
    }
}
