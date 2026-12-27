package dev.pooltime.core.tunnel

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.IOException
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket

private val V4: InetAddress = InetAddress.getByAddress(byteArrayOf(127, 0, 0, 1))
private val V6: InetAddress = InetAddress.getByAddress(ByteArray(15) + byteArrayOf(1))

/** This device has an IPv6 loopback to listen on. */
private val hasV6: Boolean by lazy {
    runCatching { ServerSocket().use { it.bind(InetSocketAddress(V6, 0)) } }.isSuccess
}

/**
 * `ServerSocket`s on the port on `127.0.0.1` and, where the device has it, `::1` (a page's
 * `localhost:<port>` may resolve to either, and must not reach another app there). Taken on
 * either: the port fails, and nothing is left listening. Other devices can't reach them (other
 * apps on this phone can, while the browser screen is open; `docs/mobile.md`).
 */
actual fun loopbackListeners(): LocalListenerFactory = LocalListenerFactory { port ->
    val servers = mutableListOf<ServerSocket>()
    try {
        servers += bound(V4, port)
        if (hasV6) servers += bound(V6, port)
    } catch (e: IOException) {
        servers.forEach { runCatching { it.close() } }
        throw e
    }
    AndroidLoopbackListener(servers)
}

private fun bound(addr: InetAddress, port: Int): ServerSocket {
    val server = ServerSocket()
    try {
        // A port another socket holds must fail here, never be shared.
        server.reuseAddress = false
        server.bind(InetSocketAddress(addr, port), BACKLOG)
    } catch (e: IOException) {
        runCatching { server.close() }
        throw e
    }
    return server
}

actual val loopbackSupported: Boolean = true

private const val BACKLOG = 64

/** One port's listeners (one per loopback); connections from any of them, in arrival order. */
internal class AndroidLoopbackListener(val servers: List<ServerSocket>) : LocalListener {
    private val accepted = Channel<LocalSocket>(Channel.UNLIMITED)
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    init {
        for (server in servers) {
            scope.launch {
                while (true) {
                    val socket = try {
                        server.accept().apply { tcpNoDelay = true }
                    } catch (_: IOException) {
                        break
                    }
                    if (accepted.trySend(AndroidLocalSocket(socket)).isFailure) {
                        runCatching { socket.close() }
                        break
                    }
                }
            }
        }
    }

    override suspend fun accept(): LocalSocket? = accepted.receiveCatching().getOrNull()

    override fun close() {
        servers.forEach { runCatching { it.close() } }
        accepted.close()
        // Connections accepted but not yet served.
        while (true) {
            val waiting = accepted.tryReceive().getOrNull() ?: break
            waiting.close()
        }
        scope.cancel()
    }
}

internal class AndroidLocalSocket(private val socket: Socket) : LocalSocket {
    private val input = socket.getInputStream()
    private val output = socket.getOutputStream()

    override suspend fun read(buf: ByteArray): Int = withContext(Dispatchers.IO) { input.read(buf) }

    override suspend fun write(bytes: ByteArray) = withContext(Dispatchers.IO) {
        output.write(bytes)
        output.flush()
    }

    override suspend fun finish() = withContext(Dispatchers.IO) { socket.shutdownOutput() }

    override fun close() {
        runCatching { socket.close() }
    }
}
