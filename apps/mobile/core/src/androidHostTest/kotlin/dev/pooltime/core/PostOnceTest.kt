package dev.pooltime.core

import dev.pooltime.core.net.platformNeverConnected
import dev.pooltime.core.net.systemTrustHttpEngine
import io.ktor.client.HttpClient
import io.ktor.client.request.get
import io.ktor.client.request.post
import io.ktor.client.request.setBody
import io.ktor.client.statement.bodyAsText
import kotlinx.coroutines.runBlocking
import java.io.InputStream
import java.net.ConnectException
import java.net.ServerSocket
import java.net.Socket
import java.util.concurrent.atomic.AtomicInteger
import kotlin.concurrent.thread
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/** A message is posted once: a connection that breaks after the server read it is an error, not a second post. */
class PostOnceTest {
    private fun head(s: InputStream): String? {
        val out = StringBuilder()
        while (!out.endsWith("\r\n\r\n")) out.append(s.read().takeIf { it >= 0 }?.toChar() ?: return null)
        return out.toString()
    }

    /** Answers a GET and keeps the connection; reads a POST and hangs up. */
    private fun serve(c: Socket, posts: AtomicInteger, afterPost: () -> Unit) = c.use {
        val s = c.getInputStream()
        while (true) {
            val h = head(s) ?: return@use
            if (h.startsWith("POST")) {
                val n = Regex("(?i)content-length: (\\d+)").find(h)!!.groupValues[1].toInt()
                repeat(n) { s.read() }
                posts.incrementAndGet()
                afterPost()
                return@use
            }
            c.getOutputStream().apply { write("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".toByteArray()); flush() }
        }
    }

    private fun postOnAKeptConnection(serverGoes: Boolean) {
        val posts = AtomicInteger()
        ServerSocket(0).use { server ->
            thread(isDaemon = true) {
                runCatching { while (true) server.accept().let { c -> thread(isDaemon = true) { runCatching { serve(c, posts) { if (serverGoes) server.close() } } } } }
            }
            val url = "http://127.0.0.1:${server.localPort}/"
            HttpClient(systemTrustHttpEngine()).use { http ->
                runBlocking {
                    assertEquals("ok", http.get(url).bodyAsText())
                    val e = assertFailsWith<Exception> { http.post(url) { setBody("Ship it") } }
                    assertFalse(platformNeverConnected(e), "the server had it")
                }
            }
        }
        assertEquals(1, posts.get())
    }

    @Test
    fun aBrokenConnectionIsNotPostedOnAgain() = postOnAKeptConnection(serverGoes = false)

    @Test
    fun aServerThatWentAfterReadingItMayHaveIt() = postOnAKeptConnection(serverGoes = true)

    @Test
    fun onlyAFailedConnectNeverConnected() {
        assertTrue(platformNeverConnected(ConnectException("refused").apply { addSuppressed(ConnectException("the other address")) }))
        assertFalse(platformNeverConnected(ConnectException("refused").apply { addSuppressed(java.io.EOFException("unexpected end of stream")) }))
    }
}
