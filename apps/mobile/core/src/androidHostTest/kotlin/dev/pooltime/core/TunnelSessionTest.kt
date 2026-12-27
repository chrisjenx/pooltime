package dev.pooltime.core

import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.PortInfo
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.tunnel.AndroidLoopbackListener
import dev.pooltime.core.tunnel.LocalListenerFactory
import dev.pooltime.core.tunnel.PortState
import dev.pooltime.core.tunnel.TunnelConnector
import dev.pooltime.core.tunnel.TunnelLink
import dev.pooltime.core.tunnel.TunnelSession
import dev.pooltime.core.tunnel.anyPortAllowed
import dev.pooltime.core.tunnel.browserUrl
import dev.pooltime.core.tunnel.loopbackListeners
import dev.pooltime.core.tunnel.machinePorts
import dev.pooltime.core.tunnel.tunnelsAvailable
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.runBlocking
import java.net.ConnectException
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicInteger
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertTrue

/** The phone side of port tunnels, on real loopback sockets with a fake fleet behind them. */
class TunnelSessionTest {
    /** A fake machine: each tunnel answers what it receives, prefixed with its own number. */
    private class EchoLink(val n: Int) : TunnelLink {
        val toMachine = Channel<ByteArray>(Channel.UNLIMITED)
        private val fromMachine = Channel<ByteArray>(Channel.UNLIMITED)
        @Volatile var closed = false
        override var closeReason: String? = null

        override suspend fun receive(): ByteArray? = fromMachine.receiveCatching().getOrNull()

        override suspend fun send(bytes: ByteArray) {
            toMachine.send(bytes)
            fromMachine.send("tunnel $n: ".encodeToByteArray() + bytes)
        }

        override suspend fun close() {
            closed = true
            fromMachine.close()
        }
    }

    private class FakeFleet : TunnelConnector {
        val links = CopyOnWriteArrayList<EchoLink>()
        val count = AtomicInteger()
        val asked = CopyOnWriteArrayList<Pair<Int, Boolean>>()
        override suspend fun connect(port: Int, anyPort: Boolean): TunnelLink {
            asked.add(port to anyPort)
            return EchoLink(count.incrementAndGet()).also { links.add(it) }
        }
    }

    private val sessions = mutableListOf<TunnelSession>()
    private val held = mutableListOf<ServerSocket>()

    @AfterTest
    fun cleanup() {
        sessions.forEach { it.stop() }
        held.forEach { it.close() }
    }

    /**
     * A port nothing listens on, each given once. From below the range the system hands out to every
     * `bind(0)` and outgoing connection, where another process could take it before its use here; the Rust tests
     * (`tests/support/ports.rs`) take theirs from below 28000.
     */
    private fun freePort(): Int {
        while (true) {
            val port = nextPort.incrementAndGet()
            if (runCatching { ServerSocket(port, 1, InetAddress.getByName("127.0.0.1")).close() }.isSuccess) return port
        }
    }

    private companion object {
        val nextPort = AtomicInteger(28_000 + (ProcessHandle.current().pid() * 101 % 3_000).toInt())
    }

    private fun session(ports: List<Int>, primary: Int, fleet: TunnelConnector = FakeFleet()) =
        TunnelSession("laptop", (ports + primary).associateWith { false }, fleet, loopbackListeners()).also { sessions.add(it) }

    private fun roundTrip(port: Int, text: String): String = Socket("127.0.0.1", port).use { s ->
        s.soTimeout = 10_000
        s.getOutputStream().write(text.encodeToByteArray())
        val buf = ByteArray(256)
        val n = s.getInputStream().read(buf)
        String(buf, 0, n)
    }

    private fun eventually(what: String, check: () -> Boolean) {
        val until = System.currentTimeMillis() + 10_000
        while (!check()) {
            if (System.currentTimeMillis() > until) throw AssertionError("timed out: $what")
            Thread.sleep(20)
        }
    }

    @Test
    fun starts_a_listener_per_port_on_loopback_only() = runBlocking {
        val (a, b) = freePort() to freePort()
        val made = CopyOnWriteArrayList<AndroidLoopbackListener>()
        val real = loopbackListeners()
        val factory = LocalListenerFactory { port -> (real.listen(port) as AndroidLoopbackListener).also { made.add(it) } }
        val s = TunnelSession("laptop", mapOf(a to false, b to false), FakeFleet(), factory).also { sessions.add(it) }
        val states = s.start()
        assertEquals(mapOf(a to PortState.Listening, b to PortState.Listening), states)
        assertEquals(setOf(a, b), s.listening())
        // One listener per port, each on the same number and bound to loopback alone.
        assertEquals(setOf(a, b), made.flatMap { l -> l.servers.map { it.localPort } }.toSet())
        made.forEach { l -> l.servers.forEach { assertTrue(it.inetAddress.isLoopbackAddress, "${it.inetAddress}") } }
        assertEquals("tunnel 1: hello", roundTrip(a, "hello"))
    }

    @Test
    fun taken_port_is_unavailable_not_remapped() = runBlocking {
        val taken = ServerSocket(0, 1, InetAddress.getByName("127.0.0.1")).also { held.add(it) }
        val free = freePort()
        val s = session(listOf(taken.localPort, free), primary = free)
        val states = s.start()
        val st = states[taken.localPort]
        assertIs<PortState.Unavailable>(st)
        assertTrue(st.reason.contains("in use on this phone"), st.reason)
        assertEquals(PortState.Listening, states[free])
        // Nothing else was opened in its place.
        assertEquals(setOf(free), s.listening())
    }

    /** This machine has an IPv6 loopback (the checks on `::1` need one). */
    private val ipv6 = runCatching { ServerSocket(0, 1, InetAddress.getByName("::1")).close() }.isSuccess

    private fun roundTripOn(host: String, port: Int, text: String): String = Socket(host, port).use { s ->
        s.soTimeout = 10_000
        s.getOutputStream().write(text.encodeToByteArray())
        val buf = ByteArray(256)
        String(buf, 0, s.getInputStream().read(buf))
    }

    @Test
    fun both_loopbacks_reach_the_tunnel() = runBlocking {
        if (!ipv6) return@runBlocking
        val port = freePort()
        val s = session(emptyList(), primary = port)
        assertEquals(PortState.Listening, s.start()[port])
        // A page's `localhost:<port>` may resolve to either; both are this tunnel.
        assertTrue(roundTripOn("::1", port, "six").endsWith(": six"))
        assertTrue(roundTripOn("127.0.0.1", port, "four").endsWith(": four"))
    }

    @Test
    fun a_port_another_app_holds_on_ipv6_loopback_is_unavailable() = runBlocking {
        if (!ipv6) return@runBlocking
        val port = freePort()
        ServerSocket(port, 1, InetAddress.getByName("::1")).also { held.add(it) }
        // The IPv4 side is free, but `localhost` could still reach the other app on `::1`.
        val s = session(emptyList(), primary = port)
        val st = s.start()[port]
        assertIs<PortState.Unavailable>(st)
        assertTrue(st.reason.contains("in use on this phone"), st.reason)
        // Nothing was left listening on the IPv4 side.
        assertFailsWith<ConnectException> { Socket("127.0.0.1", port) }
    }

    @Test
    fun each_connection_gets_its_own_grant_and_socket() = runBlocking {
        val fleet = FakeFleet()
        val port = freePort()
        val s = session(emptyList(), primary = port, fleet = fleet)
        s.start()
        val answers = (1..3).map { roundTrip(port, "GET /$it") }
        assertEquals(3, fleet.count.get())
        assertEquals(
            setOf("GET /1", "GET /2", "GET /3"),
            answers.map { it.substringAfter(": ") }.toSet(),
        )
        assertEquals(3, answers.map { it.substringBefore(":") }.toSet().size)
        // Each connection's tunnel closes with it.
        eventually("tunnels closed") { fleet.links.all { it.closed } }
    }

    @Test
    fun stop_closes_listeners_and_sockets() = runBlocking {
        val fleet = FakeFleet()
        val port = freePort()
        val s = session(emptyList(), primary = port, fleet = fleet)
        s.start()
        val open = Socket("127.0.0.1", port).apply { soTimeout = 10_000 }
        open.getOutputStream().write("hi".encodeToByteArray())
        val buf = ByteArray(64)
        assertTrue(open.getInputStream().read(buf) > 0)
        s.stop()
        // The open connection ends, its tunnel closes, and nothing listens any more.
        assertEquals(-1, open.getInputStream().read(buf))
        eventually("tunnel closed") { fleet.links.single().closed }
        eventually("listener closed") { runCatching { Socket("127.0.0.1", port).close() }.isFailure }
        assertFailsWith<ConnectException> { Socket("127.0.0.1", port) }
        open.close()
    }

    @Test
    fun a_refused_tunnel_shows_its_reason_as_a_page() = runBlocking {
        val port = freePort()
        val refusing = TunnelConnector { _, _ -> object : TunnelLink {
            override suspend fun receive(): ByteArray? = null
            override suspend fun send(bytes: ByteArray) {}
            override val closeReason = "nothing is listening on $port on laptop"
            override suspend fun close() {}
        } }
        val s = session(emptyList(), primary = port, fleet = refusing)
        s.start()
        val page = Socket("127.0.0.1", port).use { sock ->
            sock.soTimeout = 10_000
            sock.getOutputStream().write("GET / HTTP/1.1\r\nHost: x\r\n\r\n".encodeToByteArray())
            sock.getInputStream().readBytes().decodeToString()
        }
        assertTrue(page.startsWith("HTTP/1.1 502"), page)
        assertTrue(page.contains("nothing is listening on $port on laptop"), page)
    }

    @Test
    fun a_refusal_is_shown_though_the_request_was_not_read() = runBlocking {
        // Refused before anything was read, or by the tunnel after a part of it.
        val never = TunnelConnector { _, _ -> error("not allowed") }
        val later = TunnelConnector { _, _ -> object : TunnelLink {
            override suspend fun receive(): ByteArray? = null
            override suspend fun send(bytes: ByteArray) = error("closed")
            override val closeReason = "not allowed"
            override suspend fun close() {}
        } }
        for (refusing in listOf(never, later)) {
            val port = freePort()
            val s = session(emptyList(), primary = port, fleet = refusing)
            s.start()
            val page = Socket("127.0.0.1", port).use { sock ->
                sock.soTimeout = 10_000
                val head = "POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 300000\r\n\r\n"
                sock.getOutputStream().write(head.encodeToByteArray() + ByteArray(300_000))
                sock.getInputStream().readBytes().decodeToString()
            }
            assertTrue(page.startsWith("HTTP/1.1 502"), page)
            assertTrue(page.contains("not allowed"), page)
        }
    }

    @Test
    fun more_connections_than_the_cap_wait_their_turn() = runBlocking {
        val fleet = FakeFleet()
        val port = freePort()
        val s = TunnelSession("laptop", mapOf(port to false), fleet, loopbackListeners(), maxConcurrent = 2).also { sessions.add(it) }
        s.start()
        val socks = (1..4).map { Socket("127.0.0.1", port).apply { soTimeout = 10_000 } }
        socks.forEach { it.getOutputStream().write("x".encodeToByteArray()) }
        // Which two get a tunnel first is open: those that are answered.
        val served = { socks.filter { it.getInputStream().available() > 0 } }
        eventually("two tunnels") { served().size == 2 }
        Thread.sleep(200)
        assertEquals(2, fleet.count.get())
        // One closes: the next waiting connection gets its tunnel.
        served().first().close()
        eventually("a third tunnel") { fleet.count.get() == 3 }
        socks.forEach { it.close() }
        eventually("the fourth") { fleet.count.get() == 4 }
    }

    @Test
    fun each_port_asks_for_its_tunnel_the_way_it_was_opened() = runBlocking {
        val fleet = FakeFleet()
        val (listed, other, added) = Triple(freePort(), freePort(), freePort())
        val s = TunnelSession("laptop", mapOf(listed to false, other to true), fleet, loopbackListeners()).also { sessions.add(it) }
        s.start()
        assertEquals(PortState.Listening, s.add(added, anyPort = true))
        roundTrip(listed, "a")
        roundTrip(other, "b")
        roundTrip(added, "c")
        assertEquals(setOf(listed to false, other to true, added to true), fleet.asked.toSet())
    }

    @Test
    fun no_tunnels_without_both_capabilities() {
        val session = FleetSession(machine = "laptop", sessionId = "s1", ports = listOf(PortInfo(5173, "node"), PortInfo(3000, "node")))
        val other = FleetSession(machine = "mini", sessionId = "s2", ports = listOf(PortInfo(8080, "java")))
        fun snap(server: List<String>, machine: List<String>) = Snapshot(
            machines = listOf(MachineInfo(name = "laptop", capabilities = machine), MachineInfo(name = "mini", capabilities = listOf("tunnel"))),
            sessions = listOf(session, other),
            serverCapabilities = server,
        )
        assertFalse(tunnelsAvailable(null, "laptop"))
        assertFalse(tunnelsAvailable(snap(emptyList(), listOf("tunnel")), "laptop"), "an older server")
        assertFalse(tunnelsAvailable(snap(listOf("tunnel"), emptyList()), "laptop"), "an older agent")
        assertFalse(tunnelsAvailable(snap(listOf("tunnel"), listOf("tunnel")), "nowhere"))
        assertTrue(tunnelsAvailable(snap(listOf("tunnel"), listOf("tunnel")), "laptop"))
        assertFalse(anyPortAllowed(snap(listOf("tunnel"), listOf("tunnel")), "laptop"))
        assertTrue(anyPortAllowed(snap(listOf("tunnel"), listOf("tunnel", "tunnel_any_port")), "laptop"))
        assertFalse(anyPortAllowed(snap(emptyList(), listOf("tunnel", "tunnel_any_port")), "laptop"))
        assertEquals(listOf(3000, 5173), machinePorts(snap(listOf("tunnel"), listOf("tunnel")), "laptop"))
        assertEquals("http://127.0.0.1:5173/", browserUrl(5173))
    }

    @Test
    fun error_pages_escape_the_reason() {
        val r = TunnelSession.errorResponse("laptop", 5173, "<script>x</script>")
        assertTrue(r.contains("&lt;script&gt;"))
        val body = r.substringAfter("\r\n\r\n")
        assertTrue(r.contains("Content-Length: ${body.encodeToByteArray().size}\r\n"))
    }
}
