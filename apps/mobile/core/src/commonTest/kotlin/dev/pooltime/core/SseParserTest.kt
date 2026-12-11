package dev.pooltime.core

import dev.pooltime.core.net.SseEvent
import dev.pooltime.core.net.SseException
import dev.pooltime.core.net.SseParser
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith

class SseParserTest {
    private val stream = "event: snapshot\ndata: {\"a\":1}\n\n: keepalive\n\nevent: x\r\ndata: l1\r\ndata:l2\r\nid: 7\r\n\r\ndata: plain\n\n"
    private val expected = listOf(
        SseEvent("snapshot", "{\"a\":1}"),
        SseEvent("x", "l1\nl2", "7"),
        // The last event id stays until another arrives (the spec's "last event ID").
        SseEvent(null, "plain", "7"),
    )

    @Test
    fun parsesWholeStream() {
        assertEquals(expected, SseParser().push(stream))
    }

    @Test
    fun anyChunkingGivesTheSameEvents() {
        for (size in 1..stream.length) {
            val p = SseParser()
            val out = stream.chunked(size).flatMap { p.push(it) }
            assertEquals(expected, out, "chunk size $size")
        }
    }

    @Test
    fun crlfSplitAcrossChunksIsOneLineEnd() {
        val p = SseParser()
        val out = p.push("data: a\r") + p.push("\n\r") + p.push("\n")
        assertEquals(listOf(SseEvent(null, "a")), out)
    }

    @Test
    fun commentsAndEventsWithoutDataDispatchNothing() {
        assertEquals(emptyList(), SseParser().push(": ping\n\nevent: lonely\n\n"))
    }

    @Test
    fun incompleteEventIsHeldUntilTheBlankLine() {
        val p = SseParser()
        assertEquals(emptyList(), p.push("data: half"))
        assertEquals(listOf(SseEvent(null, "half")), p.push("\n\n"))
    }

    @Test
    fun overlongLineFails() {
        assertFailsWith<SseException> { SseParser(maxLine = 8).push("data: 0123456789") }
    }
}
