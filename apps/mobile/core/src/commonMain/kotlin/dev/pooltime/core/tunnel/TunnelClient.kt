package dev.pooltime.core.tunnel

import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.PortInfo
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.store.Preferences
import io.ktor.client.plugins.websocket.DefaultClientWebSocketSession
import io.ktor.websocket.Frame
import io.ktor.websocket.close
import io.ktor.websocket.readBytes
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlin.concurrent.Volatile
import kotlin.coroutines.CoroutineContext
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.sync.withPermit
import kotlinx.coroutines.withTimeoutOrNull

/**
 * Port tunnels (`docs/fleet.md`, "Tunnels"): the phone listens on the same port numbers on its
 * own loopback, and each connection the browser opens becomes a websocket to the fleet server,
 * which the machine's agent joins with a connection to its own `127.0.0.1:<port>`.
 */

/** A port's listener on the phone. */
sealed interface PortState {
    data object Listening : PortState

    /** Not listening: the number is taken on this phone (it is never moved to another). */
    data class Unavailable(val reason: String) : PortState
}

/** One tunnel: the bytes of one TCP connection to the machine's port. */
interface TunnelLink {
    /** The next bytes from the machine; null once it has closed. */
    suspend fun receive(): ByteArray?

    suspend fun send(bytes: ByteArray)

    /** Why the machine's side closed, when it said (only known after [receive] returned null). */
    val closeReason: String?

    suspend fun close()
}

/** The listeners for one browser screen: each of [ports] with whether it needs `any_port`. */
fun interface TunnelSessionFactory {
    fun create(machine: String, sessionId: String, ports: Map<Int, Boolean>): TunnelSession
}

/**
 * Opens a tunnel to a port of one machine, asking with `any_port` when [anyPort] (no session there
 * lists the port); throws with a readable message when refused.
 */
fun interface TunnelConnector {
    suspend fun connect(port: Int, anyPort: Boolean): TunnelLink
}

/** A connection the browser opened to a listener. */
interface LocalSocket {
    /** Bytes read into [buf]; -1 at the end. */
    suspend fun read(buf: ByteArray): Int

    suspend fun write(bytes: ByteArray)

    /** Nothing more will be written; what the other side still sends can be read. */
    suspend fun finish()

    fun close()
}

/** A listener on the phone's loopback. */
interface LocalListener {
    /** The next connection; null once closed. */
    suspend fun accept(): LocalSocket?

    fun close()
}

/** Listens on `<port>` on this phone's loopback; throws when the port is taken. */
fun interface LocalListenerFactory {
    fun listen(port: Int): LocalListener
}

/** Listeners on this platform's loopback (Android: `ServerSocket`s on 127.0.0.1 and ::1). */
expect fun loopbackListeners(): LocalListenerFactory

/** This platform can open port tunnels (Android now; iOS is a later phase). */
expect val loopbackSupported: Boolean

/** Both the server and [machine] open tunnels. */
fun tunnelsAvailable(snapshot: Snapshot?, machine: String): Boolean {
    snapshot ?: return false
    val m = snapshot.machines.firstOrNull { it.name == machine } ?: return false
    return ServerCapability.TUNNEL in snapshot.serverCapabilities && Capability.TUNNEL in m.capabilities
}

/** [machine] also opens ports no session owns ("Open another port…"). */
fun anyPortAllowed(snapshot: Snapshot?, machine: String): Boolean =
    tunnelsAvailable(snapshot, machine) &&
        snapshot!!.machines.first { it.name == machine }.capabilities.contains(Capability.TUNNEL_ANY_PORT)

/** Every port [machine]'s sessions listen on: these need no `any_port`. */
fun machinePorts(snapshot: Snapshot?, machine: String): List<Int> = machinePortInfos(snapshot, machine).map { it.port }

/** [machinePorts] with their processes (`3000 · node`), one per port, by number. */
fun machinePortInfos(snapshot: Snapshot?, machine: String): List<PortInfo> =
    snapshot?.sessions.orEmpty().filter { it.machine == machine }.flatMap { it.ports }.distinctBy { it.port }.sortedBy { it.port }

/** Where the in-app browser opens [port]: the phone's own loopback, at the root. */
fun browserUrl(port: Int): String = "http://127.0.0.1:$port/"

/**
 * The listeners for one browser screen: [ports] (the one opened, and any others opened from the
 * screen), each with whether it is asked for with `any_port`, on the same numbers on this phone.
 * Each accepted connection gets its own tunnel; at most [maxConcurrent] are open at once, the
 * others wait their turn.
 */
class TunnelSession(
    val machine: String,
    ports: Map<Int, Boolean>,
    private val connector: TunnelConnector,
    private val listeners: LocalListenerFactory = loopbackListeners(),
    context: CoroutineContext = Dispatchers.Default,
    maxConcurrent: Int = MAX_CONCURRENT,
) {
    private val initial: Map<Int, Boolean> = ports.toMap()
    val ports: List<Int> = initial.keys.sorted()

    /** Whether each listening port is asked for with `any_port`. */
    private val anyPort = mutableMapOf<Int, Boolean>()
    private val scope = CoroutineScope(SupervisorJob() + context)
    private val permits = Semaphore(maxConcurrent)
    private val lock = Mutex()
    private val open = mutableMapOf<Int, LocalListener>()
    private val sockets = mutableSetOf<LocalSocket>()
    private val links = mutableSetOf<TunnelLink>()

    @Volatile
    private var stopped = false

    /** Listen on every port; each is listening or unavailable. */
    suspend fun start(): Map<Int, PortState> = ports.associateWith { add(it, initial[it] == true) }

    /** Listen on one more port; [anyPort]: no session lists it. */
    suspend fun add(port: Int, anyPort: Boolean = false): PortState {
        lock.withLock {
            if (stopped) return PortState.Unavailable("closed")
            if (port in open) return PortState.Listening
        }
        val l = try {
            listeners.listen(port)
        } catch (e: CancellationException) {
            throw e
        } catch (e: Throwable) {
            return PortState.Unavailable("port $port is in use on this phone")
        }
        lock.withLock {
            if (stopped) {
                l.close()
                return PortState.Unavailable("closed")
            }
            open[port] = l
            this.anyPort[port] = anyPort
        }
        scope.launch { acceptLoop(port, l) }
        return PortState.Listening
    }

    private suspend fun acceptLoop(port: Int, l: LocalListener) {
        while (true) {
            val sock = l.accept() ?: return
            val tracked = lock.withLock { if (stopped) false else sockets.add(sock) }
            if (!tracked) {
                sock.close()
                return
            }
            scope.launch {
                try {
                    permits.withPermit { serve(port, sock) }
                } finally {
                    sock.close()
                    lock.withLock { sockets.remove(sock) }
                }
            }
        }
    }

    private suspend fun serve(port: Int, sock: LocalSocket) {
        val any = lock.withLock { anyPort[port] == true }
        val link = try {
            connector.connect(port, any)
        } catch (e: CancellationException) {
            throw e
        } catch (e: Throwable) {
            val rest = scope.launch { discard(sock) }
            errorPage(sock, port, e.message ?: "the tunnel could not be opened", rest)
            return
        }
        lock.withLock { links.add(link) }
        try {
            pipe(sock, link, port)
        } finally {
            lock.withLock { links.remove(link) }
            runCatching { link.close() }
        }
    }

    private suspend fun pipe(sock: LocalSocket, link: TunnelLink, port: Int) {
        val up = scope.launch {
            val buf = ByteArray(CHUNK)
            try {
                while (true) {
                    val n = sock.read(buf)
                    if (n < 0) break
                    if (n > 0) link.send(buf.copyOf(n))
                }
            } catch (e: CancellationException) {
                throw e
            } catch (_: Throwable) {
            }
            runCatching { link.close() }
            // The tunnel may have gone first: see [errorPage].
            discard(sock)
        }
        var received = false
        try {
            while (true) {
                val bytes = link.receive() ?: break
                received = true
                sock.write(bytes)
            }
        } catch (e: CancellationException) {
            throw e
        } catch (_: Throwable) {
        }
        // Refused before a byte came back: tell the browser why, as a page.
        val reason = link.closeReason?.takeIf { it.isNotBlank() }
        if (!received && reason != null) errorPage(sock, port, reason, up)
        up.cancel()
        sock.close()
    }

    /**
     * Shows the browser [reason] as a page. [reading] reads what the browser sends until it closes,
     * which it does once it has the page: closing a socket with some of the request unread resets
     * the connection, and the browser then drops the page it was just sent.
     */
    private suspend fun errorPage(sock: LocalSocket, port: Int, reason: String, reading: Job) {
        runCatching {
            sock.write(errorResponse(machine, port, reason).encodeToByteArray())
            sock.finish()
        }
        withTimeoutOrNull(PAGE_READ_WITHIN) { reading.join() }
    }

    /** Reads what [sock] still gets, to no use, until it closes. */
    private suspend fun discard(sock: LocalSocket) {
        val buf = ByteArray(CHUNK)
        try {
            while (sock.read(buf) >= 0) Unit
        } catch (e: CancellationException) {
            throw e
        } catch (_: Throwable) {
        }
    }

    /** Close every listener, connection and tunnel (at once, on another thread); idempotent. */
    fun stop() {
        if (stopped) return
        stopped = true
        // The scope is only cancelled at the end of this job, so the cleanup itself runs whole.
        scope.launch {
            val (ls, ss, ks) = lock.withLock {
                Triple(open.values.toList(), sockets.toList(), links.toList()).also {
                    open.clear()
                    sockets.clear()
                    links.clear()
                }
            }
            ls.forEach { runCatching { it.close() } }
            ss.forEach { runCatching { it.close() } }
            ks.forEach { runCatching { it.close() } }
            scope.cancel()
        }
    }

    val isStopped: Boolean get() = stopped

    /** Listening ports now. */
    suspend fun listening(): Set<Int> = lock.withLock { open.keys.toSet() }

    companion object {
        /** The server allows 32 per view. */
        const val MAX_CONCURRENT = 32
        const val CHUNK = 16 * 1024

        /** How long a browser may take to read an error page and close; then it is closed on. */
        const val PAGE_READ_WITHIN = 2_000L

        /** An HTTP 502 page saying why [port] on [machine] could not be reached. */
        fun errorResponse(machine: String, port: Int, reason: String): String {
            val esc = reason.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")
            val body = "<!doctype html><html><head><meta name=viewport content=\"width=device-width\">" +
                "<title>localhost:$port unavailable</title></head><body style=\"font-family:sans-serif;padding:16px\">" +
                "<h3>Can't open localhost:$port on $machine</h3><p>$esc</p></body></html>"
            val bytes = body.encodeToByteArray().size
            return "HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/html; charset=utf-8\r\n" +
                "Content-Length: $bytes\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n$body"
        }
    }
}

/** Tunnels through the fleet the app is connected to now. */
fun fleetTunnels(api: () -> FleetApi?): TunnelSessionFactory = TunnelSessionFactory { machine, sessionId, ports ->
    TunnelSession(machine, ports, TunnelConnector { port, anyPort ->
        val fleet = api() ?: error("not connected to a fleet")
        FleetTunnelConnector(fleet, machine, sessionId).connect(port, anyPort)
    })
}

/** Tunnels through the fleet server: a grant, then the view websocket. */
class FleetTunnelConnector(
    private val api: FleetApi,
    private val machine: String,
    private val sessionId: String?,
) : TunnelConnector {
    override suspend fun connect(port: Int, anyPort: Boolean): TunnelLink {
        var tries = 0
        while (true) {
            try {
                val grant = api.tunnelGrant(machine, port, sessionId, anyPort)
                return KtorTunnelLink(api.tunnelSocket(grant.id))
            } catch (e: ApiError.Server) {
                // The server's limit: wait for a place.
                if (e.status != 429 || ++tries > LIMIT_RETRIES) throw e
                delay(LIMIT_WAIT)
            }
        }
    }

    companion object {
        const val LIMIT_RETRIES = 40
        const val LIMIT_WAIT = 250L
    }
}

/** A tunnel over a Ktor websocket: binary frames both ways. */
class KtorTunnelLink(private val ws: DefaultClientWebSocketSession) : TunnelLink {
    override var closeReason: String? = null
        private set

    override suspend fun receive(): ByteArray? {
        while (true) {
            val frame = ws.incoming.receiveCatching().getOrNull()
            if (frame == null) {
                closeReason = withTimeoutOrNull(2_000) { ws.closeReason.await() }?.message
                return null
            }
            when (frame) {
                is Frame.Binary, is Frame.Text -> return frame.readBytes()
                else -> continue
            }
        }
    }

    override suspend fun send(bytes: ByteArray) {
        ws.send(Frame.Binary(true, bytes))
    }

    override suspend fun close() {
        runCatching { ws.close() }
        ws.cancel()
    }
}

/**
 * Whose web data (cookies, storage, cache) the in-app browser holds. Every machine's pages are on
 * `127.0.0.1:<port>`, the same origins, so opening another machine's page must start from clean
 * data, or one machine's cookies would be sent to another's dev server.
 */
class BrowserWebData(private val prefs: Preferences) {
    /** The browser's data must be cleared before it shows [machine]'s pages. */
    fun needsClear(machine: String): Boolean = prefs.get(KEY) != machine

    /** The data was cleared; from now on it is [machine]'s. */
    fun cleared(machine: String) = prefs.set(KEY, machine)

    private companion object {
        const val KEY = "browser.web_data_machine"
    }
}
