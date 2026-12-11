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

/** The pages of a PDF, scrollable. */
@Composable
expect fun PdfView(bytes: ByteArray, modifier: Modifier)

/** An HTML page with scripts and network loads off (a mock a session made, say). */
@Composable
expect fun HtmlView(html: String, modifier: Modifier)

/** Shared by both platforms: forbid scripts and every network load, allow inline styles and data: images. */
fun sandboxed(html: String): String =
    "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src data:; style-src 'unsafe-inline'; font-src data:\">" +
        "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">" + html
