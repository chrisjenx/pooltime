package dev.pooltime.core

import dev.pooltime.core.transcript.HtmlAssets
import kotlinx.coroutines.test.runTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class HtmlAssetsTest {
    private val page = "/Users/me/src/site/mock/index.html"
    private val files = mapOf(
        "/Users/me/src/site/mock/styles/app.css" to "body{background:url(../img/bg.png)} @font-face{src:url('fonts/a.woff2')}",
        "/Users/me/src/site/mock/img/bg.png" to "PNG1",
        "/Users/me/src/site/mock/img/logo.svg" to "<svg/>",
        "/Users/me/src/site/mock/styles/fonts/a.woff2" to "FONT",
        "/Users/me/src/site/mock/app.js" to "console.log('</script>')",
        "/Users/me/src/site/shared/hero.jpg" to "JPG",
    ).mapValues { it.value.encodeToByteArray() }

    private val html = """
        <html><head>
        <link rel="stylesheet" href="styles/app.css">
        <link rel="stylesheet" href="https://cdn.example.com/x.css">
        <script src="app.js"></script>
        </head><body>
        <img src="img/logo.svg" alt="logo"><img src="../shared/hero.jpg">
        <img src="missing.png">
        <a href="img/bg.png">a link stays a link</a>
        <div style="background-image:url('img/bg.png')"></div>
        </body></html>
    """.trimIndent()

    @Test
    fun localAssetsAreInlinedAndRemoteOnesLeft() = runTest {
        val asked = ArrayList<String>()
        val r = HtmlAssets.inline(html, page, scripts = false) { p -> asked += p; files[p] }
        assertTrue("<style>/* app.css */" in r.html)
        assertFalse("href=\"styles/app.css\"" in r.html)
        assertTrue("data:image/png;base64," in r.html, "the stylesheet's background and the inline style")
        assertTrue("data:font/woff2;base64," in r.html, "the stylesheet's font, relative to the stylesheet")
        assertTrue("src=\"data:image/svg+xml;base64," in r.html)
        assertTrue("src=\"data:image/jpeg;base64," in r.html)
        assertTrue("https://cdn.example.com/x.css" in r.html, "remote stays (the viewer blocks it)")
        assertTrue("<a href=\"img/bg.png\">" in r.html, "links to pages are not assets")
        assertTrue("<script src=\"app.js\"></script>" in r.html, "scripts off: not fetched")
        assertFalse("/Users/me/src/site/mock/app.js" in asked)
        assertEquals(listOf("/Users/me/src/site/mock/missing.png"), r.missing)
    }

    @Test
    fun scriptsAreInlinedOnlyWhenAllowed() = runTest {
        val r = HtmlAssets.inline(html, page, scripts = true) { files[it] }
        assertTrue("<script>console.log('<\\/script>')</script>" in r.html, r.html)
    }

    @Test
    fun atMostAFewAssetsAreFetched() = runTest {
        val many = (1..100).joinToString("") { "<img src=\"i$it.png\">" }
        var n = 0
        val r = HtmlAssets.inline(many, page, scripts = false) { n++; "x".encodeToByteArray() }
        assertEquals(HtmlAssets.MAX_ASSETS, n)
        assertEquals(HtmlAssets.MAX_ASSETS, r.inlined)
    }
}
