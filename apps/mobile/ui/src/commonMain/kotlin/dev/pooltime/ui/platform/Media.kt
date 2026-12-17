package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier

/** A picked photo, downscaled on the device (≤ 1568 px long edge) and JPEG-encoded, as base64. */
data class PickedImage(val ext: String, val base64: String)

/** Longest edge sent to a session or to Claude (Anthropic's recommended size). */
const val MAX_IMAGE_EDGE = 1568

/** Returns a function that opens the system photo picker; [onPicked] gets the result. */
@Composable
expect fun rememberImagePicker(onPicked: (PickedImage) -> Unit): () -> Unit

/**
 * Returns a function that opens the system's file picker (any type) for a file to upload to a
 * session's folder, or null where the app can't pick files yet (iOS): the composer then offers no
 * File. [onPicked] gets the file, to be read as a stream.
 */
@Composable
expect fun rememberFilePicker(onPicked: (dev.pooltime.core.upload.UploadSource) -> Unit): (() -> Unit)?

/** The pages of a PDF, scrollable. */
@Composable
expect fun PdfView(bytes: ByteArray, modifier: Modifier)

/**
 * An HTML page (a mock a session made, say, with its own files already inlined) that loads nothing
 * from anywhere: scripts off unless [scripts], every network load blocked. A tapped link is handed
 * to [onLink]: a web URL as it is, a link to another file of the page as its path on the machine
 * (resolved against [path]).
 */
@Composable
expect fun HtmlView(html: String, modifier: Modifier, path: String = "/index.html", scripts: Boolean = false, onLink: (String) -> Unit = {})

/** The made-up origin a page is shown under, so its relative links resolve to paths on the machine. */
const val PAGE_ORIGIN = "https://file.pooltime.invalid"

/** The page's base URL: its path under [PAGE_ORIGIN]. */
fun pageBase(path: String): String = PAGE_ORIGIN + (if (path.startsWith("/")) "" else "/") + path.split('/').joinToString("/") { encodeSegment(it) }

private fun encodeSegment(s: String): String = buildString {
    for (b in s.encodeToByteArray()) {
        val c = b.toInt() and 0xff
        if (c.toChar().isLetterOrDigit() && c < 128 || c.toChar() in "-._~") append(c.toChar()) else append("%" + c.toString(16).uppercase().padStart(2, '0'))
    }
}

/** A URL a page navigated to: a path on the machine for [PAGE_ORIGIN] links, else the URL itself. */
fun pageLink(url: String): String {
    if (!url.startsWith("$PAGE_ORIGIN/")) return url
    val raw = url.removePrefix(PAGE_ORIGIN).substringBefore('#').substringBefore('?')
    val bytes = ArrayList<Byte>()
    var i = 0
    while (i < raw.length) {
        val c = raw[i]
        if (c == '%' && i + 2 <= raw.lastIndex) {
            val v = raw.substring(i + 1, i + 3).toIntOrNull(16)
            if (v != null) {
                bytes += v.toByte()
                i += 3
                continue
            }
        }
        c.toString().encodeToByteArray().forEach { bytes += it }
        i++
    }
    return bytes.toByteArray().decodeToString().let { if (it.startsWith("/~/")) it.removePrefix("/") else it }
}

/** Shared by both platforms: forbid every network load (and scripts unless [scripts]); inline styles and data: files only. */
fun sandboxed(html: String, scripts: Boolean = false): String =
    "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src data:; media-src data:; style-src 'unsafe-inline' data:; font-src data:; form-action 'none'; webrtc 'block'" +
        (if (scripts) "; script-src 'unsafe-inline'" else "") + "\">" +
        "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">" +
        (if (scripts) NO_WEBRTC else "") + html

/**
 * Runs before the page's own scripts: no WebRTC, whose connections a content security policy
 * does not cover everywhere (best effort; the web views load nothing else from the network).
 */
private const val NO_WEBRTC = "<script>(function(){for(const k of ['RTCPeerConnection','webkitRTCPeerConnection'," +
    "'RTCDataChannel','RTCSessionDescription','RTCIceCandidate']){try{Object.defineProperty(window,k,{value:undefined," +
    "writable:false,configurable:false})}catch(e){}}})();</script>"
