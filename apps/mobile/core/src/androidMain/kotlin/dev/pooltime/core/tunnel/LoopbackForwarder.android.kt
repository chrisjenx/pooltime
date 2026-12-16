package dev.pooltime.core.tunnel

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.io.IOException
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket

/**
 * `ServerSocket`s bound to 127.0.0.1 only: other devices can't reach them (other apps on this
 * phone can, while the browser screen is open; `docs/mobile.md`).
 */
actual fun loopbackListeners(): LocalListenerFactory = LocalListenerFactory { port ->
    val server = ServerSocket()
    try {
        // A port another socket holds must fail here, never be shared.
        server.reuseAddress = false
        server.bind(InetSocketAddress(InetAddress.getByAddress(byteArrayOf(127, 0, 0, 1)), port), BACKLOG)
    } catch (e: IOException) {
        runCatching { server.close() }
        throw e
    }
    AndroidLoopbackListener(server)
}

actual val loopbackSupported: Boolean = true

private const val BACKLOG = 64

internal class AndroidLoopbackListener(val server: ServerSocket) : LocalListener {
    override suspend fun accept(): LocalSocket? = withContext(Dispatchers.IO) {
        try {
            AndroidLocalSocket(server.accept().apply { tcpNoDelay = true })
        } catch (_: IOException) {
            null
        }
    }

    override fun close() {
        runCatching { server.close() }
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

    override fun close() {
        runCatching { socket.close() }
    }
}
