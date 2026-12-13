package dev.pooltime.core

import dev.pooltime.core.transcript.HtmlAssets
import dev.pooltime.core.transcript.codeSpanPath
import dev.pooltime.core.transcript.fileLinks
import dev.pooltime.core.transcript.parseUserText
import dev.pooltime.core.transcript.stripReminders
import kotlinx.coroutines.runBlocking
import kotlin.random.Random
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

/**
 * The link and harness regexes on long input, on a thread with a small stack (the JVM regex engine
 * recurses per repetition of a group; a background dispatcher thread has about 1 MiB).
 */
class RegexStackTest {
    private fun onSmallStack(block: () -> Unit) {
        var failure: Throwable? = null
        val t = Thread(null, { runCatching(block).onFailure { failure = it } }, "small-stack", 512L * 1024)
        t.start()
        t.join()
        failure?.let { throw it }
    }

    private val base64 = run {
        val chars = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
        val r = Random(7)
        String(CharArray(200_000) { chars[r.nextInt(chars.length)] })
    }
    private val slashes = "a/".repeat(5_000)

    @Test
    fun file_links_survive_long_tokens() = onSmallStack {
        assertEquals(emptyList(), fileLinks(base64))
        assertEquals(emptyList(), fileLinks(slashes))
        // Paths around a long token are still found.
        val text = "see /tmp/a.png then $base64 and src/b.rs, $slashes ~/c.md"
        assertEquals(listOf("/tmp/a.png", "src/b.rs", "~/c.md"), fileLinks(text).map { it.second })
        // A long but legal path (under the token cap) still links.
        val deep = "/" + "dir/".repeat(120) + "x.txt"
        assertEquals(listOf(deep), fileLinks(deep).map { it.second })
        // The longest tokens still matched, in every shape the folder loop repeats on.
        val n = dev.pooltime.core.transcript.MAX_TOKEN
        for (tok in listOf("a/".repeat(n / 2), "/a".repeat(n / 2), "a\\ ".repeat(n / 3), "a%20/".repeat(n / 5), "a/".repeat(n / 2 - 3) + "x.md")) {
            assertTrue(tok.length <= n, "${tok.length}")
            fileLinks(tok)
            fileLinks("see $tok and more")
        }
        assertNull(codeSpanPath(base64))
        assertNull(codeSpanPath(slashes))
    }

    @Test
    fun harness_and_html_regexes_survive_long_input() = onSmallStack {
        val note = "<task-notification><task-id>t1</task-id><summary>$base64</summary></task-notification>"
        assertEquals(1, parseUserText(note).size)
        assertEquals(base64, stripReminders("$base64<system-reminder>$base64</system-reminder>").trim())
        val html = "<html><body><img src=\"a.png\"><p>$base64</p><div style=\"background:url($slashes)\"></div></body></html>"
        runBlocking { HtmlAssets.inline(html, "/tmp/site/index.html", scripts = false) { null } }
    }
}
