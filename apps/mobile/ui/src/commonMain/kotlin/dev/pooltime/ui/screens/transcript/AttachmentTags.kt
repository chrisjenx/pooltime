package dev.pooltime.ui.screens.transcript

import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.OffsetMapping
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.input.TransformedText
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import dev.pooltime.core.drafts.AttachmentState
import dev.pooltime.core.drafts.AttachmentUi
import dev.pooltime.core.drafts.guardEdit
import dev.pooltime.core.drafts.tokensIn
import dev.pooltime.core.upload.UploadPhase
import dev.pooltime.ui.platform.rememberDecodedImage
import kotlin.io.encoding.Base64

/**
 * What an attachment's tag reads as in the composer: the tag itself once ready (`[Image #1]`), with
 * how its upload is doing while it goes (`[File #2: notes.pdf · 42%]`), or that it failed.
 */
fun tagLabel(a: AttachmentUi): String {
    val core = a.token.removeSuffix("]")
    val pct = a.fraction?.let { (it * 100).toInt().coerceIn(0, 100) }
    val how = when (a.state) {
        AttachmentState.Ready -> return a.token
        AttachmentState.Failed -> "failed"
        AttachmentState.Uploading -> when (a.phase) {
            UploadPhase.Uploading -> pct?.let { "$it%" } ?: "…"
            UploadPhase.Waiting -> "waiting" + (pct?.let { " $it%" } ?: "")
            UploadPhase.Finishing -> "saving…"
            else -> "…"
        }
    }
    return "$core · $how]"
}

/** How an upload under way is doing, in words. */
fun uploadStatus(a: AttachmentUi): String {
    val pct = a.fraction?.let { (it * 100).toInt().coerceIn(0, 100) }
    return when (a.phase) {
        UploadPhase.Queued -> "Waiting for the uploads before it"
        UploadPhase.Hashing, null -> "Reading the file…"
        UploadPhase.Uploading -> "Uploading to the session's folder" + (pct?.let { ": $it%" } ?: "…")
        UploadPhase.Waiting -> "Waiting for the network" + (pct?.let { " ($it% sent)" } ?: "…")
        UploadPhase.Finishing -> "Saving on the machine…"
        UploadPhase.Failed -> a.error ?: "The upload failed."
    }
}

/** The colours of a tag in each state. */
data class TagColors(
    val ready: Color,
    val onReady: Color,
    val busy: Color,
    val onBusy: Color,
    val failed: Color,
    val onFailed: Color,
)

@Composable
fun tagColors(): TagColors {
    val c = MaterialTheme.colorScheme
    return TagColors(c.secondaryContainer, c.onSecondaryContainer, c.surfaceVariant, c.onSurfaceVariant.copy(alpha = 0.7f), c.errorContainer, c.onErrorContainer)
}

/**
 * Draws each attachment's tag in the composer's text as one chip ([tagLabel] on a tinted
 * background). The text is unchanged; offsets inside a tag map to inside its chip and back, so a tap
 * on a chip puts the cursor inside its tag, which [guardAttachments] reads as a tap.
 */
data class AttachmentTags(private val attachments: List<AttachmentUi>, private val colors: TagColors) : VisualTransformation {
    override fun filter(text: AnnotatedString): TransformedText {
        val tokens = tokensIn(text.text, attachments.associate { it.id to it.token })
        if (tokens.isEmpty()) return TransformedText(text, OffsetMapping.Identity)
        val byId = attachments.associateBy { it.id }
        val out = AnnotatedString.Builder()
        val segs = ArrayList<Seg>()
        var at = 0
        for (t in tokens) {
            out.append(text.subSequence(at, t.start))
            val a = byId.getValue(t.id)
            val (bg, fg) = when (a.state) {
                AttachmentState.Ready -> colors.ready to colors.onReady
                AttachmentState.Uploading -> colors.busy to colors.onBusy
                AttachmentState.Failed -> colors.failed to colors.onFailed
            }
            val start = out.length
            out.withStyle(SpanStyle(background = bg, color = fg, fontWeight = FontWeight.Medium)) { append(tagLabel(a)) }
            segs += Seg(t.start, t.end, start, out.length)
            at = t.end
        }
        out.append(text.subSequence(at, text.length))
        return TransformedText(out.toAnnotatedString(), TagMapping(segs, text.length, out.length))
    }
}

/** A tag at [o0]..[o1] in the text, drawn at [d0]..[d1]. */
private class Seg(val o0: Int, val o1: Int, val d0: Int, val d1: Int)

private class TagMapping(private val segs: List<Seg>, private val oLen: Int, private val dLen: Int) : OffsetMapping {
    override fun originalToTransformed(offset: Int): Int {
        var shift = 0
        for (s in segs) {
            if (offset <= s.o0) break
            if (offset >= s.o1) {
                shift += (s.d1 - s.d0) - (s.o1 - s.o0)
                continue
            }
            return (s.d0 + (offset - s.o0) * (s.d1 - s.d0) / (s.o1 - s.o0)).coerceIn(s.d0, s.d1)
        }
        return (offset + shift).coerceIn(0, dLen)
    }

    override fun transformedToOriginal(offset: Int): Int {
        var shift = 0
        for (s in segs) {
            if (offset <= s.d0) break
            if (offset >= s.d1) {
                shift += (s.o1 - s.o0) - (s.d1 - s.d0)
                continue
            }
            // Strictly inside the tag: a tap here is a tap on the chip.
            val len = s.o1 - s.o0
            return s.o0 + ((offset - s.d0) * len / (s.d1 - s.d0)).coerceIn(1, len - 1)
        }
        return (offset + shift).coerceIn(0, oLen)
    }
}

/**
 * [onValue] with the attachments' tags kept whole ([guardEdit]): one backspace takes a whole tag,
 * the cursor never stays inside one, and a tap on one (with [pointer] input) calls [onTap] with its id.
 */
fun guardAttachments(
    value: TextFieldValue,
    attachments: List<AttachmentUi>,
    onValue: (TextFieldValue) -> Unit,
    onTap: (Int) -> Unit,
    /** Whether the edit came from a pointer (a tap), so a jump into a tag is a tap on it. */
    pointer: () -> Boolean = { true },
): (TextFieldValue) -> Unit = { nv ->
    if (attachments.isEmpty()) {
        onValue(nv)
    } else {
        val g = guardEdit(value.text, value.selection.start, value.selection.end, nv.text, nv.selection.start, nv.selection.end, attachments.associate { it.id to it.token }, pointer())
        if (g.text == nv.text && g.selStart == nv.selection.start && g.selEnd == nv.selection.end) onValue(nv) else onValue(TextFieldValue(g.text, TextRange(g.selStart, g.selEnd)))
        g.tapped?.let(onTap)
    }
}

/** Test tag of an attachment's dialog. */
const val ATTACHMENT_DIALOG = "attachment-dialog"

/**
 * A tapped tag: a pasted image's preview, an upload's progress (cancel), its failure (retry when the
 * file is still at hand) or where it went on the machine ([onOpen] shows it); remove takes it out of
 * the reply.
 */
@Composable
fun AttachmentDialog(a: AttachmentUi, onRemove: () -> Unit, onRetry: () -> Unit, onOpen: (() -> Unit)?, onDismiss: () -> Unit) {
    AlertDialog(
        onDismissRequest = onDismiss,
        modifier = Modifier.testTag(ATTACHMENT_DIALOG),
        title = { Text(if (a.image) "Image #${a.id}" else a.name, maxLines = 2) },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                if (!a.image && a.name.isNotEmpty() && a.state != AttachmentState.Ready) Text("File #${a.id}", style = MaterialTheme.typography.labelMedium)
                when (a.state) {
                    AttachmentState.Ready -> {
                        val data = a.data
                        if (data != null) {
                            val bytes = remember(data) { runCatching { Base64.decode(data) }.getOrDefault(ByteArray(0)) }
                            val img = rememberDecodedImage(bytes)
                            Box(Modifier.fillMaxWidth().heightIn(min = 120.dp, max = 360.dp), contentAlignment = Alignment.Center) {
                                val painter = img?.getOrNull()
                                when {
                                    painter != null -> Image(painter, "Image #${a.id}", contentScale = ContentScale.Fit, modifier = Modifier.fillMaxWidth())
                                    img == null -> CircularProgressIndicator()
                                    else -> Text("This image can't be shown here.")
                                }
                            }
                            Text("Sent with your reply.", style = MaterialTheme.typography.bodySmall)
                        } else {
                            Text("On the session's machine at ${a.path}. Claude gets this path when you send.", style = MaterialTheme.typography.bodyMedium)
                        }
                    }
                    AttachmentState.Uploading -> {
                        Text(uploadStatus(a), style = MaterialTheme.typography.bodyMedium)
                        val f = a.fraction
                        if (a.phase == UploadPhase.Uploading && f != null) LinearProgressIndicator(progress = { f }, modifier = Modifier.fillMaxWidth()) else LinearProgressIndicator(Modifier.fillMaxWidth())
                    }
                    AttachmentState.Failed -> Text(a.error ?: "The upload failed.", style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.error)
                }
            }
        },
        confirmButton = {
            when {
                a.state == AttachmentState.Failed && a.canRetry -> TextButton(onClick = onRetry) { Text("Retry") }
                a.state == AttachmentState.Ready && a.data == null && onOpen != null -> TextButton(onClick = onOpen) { Text("Open") }
                else -> TextButton(onClick = onDismiss) { Text("Close") }
            }
        },
        dismissButton = {
            TextButton(onClick = onRemove) { Text(if (a.state == AttachmentState.Uploading) "Cancel upload" else "Remove") }
        },
    )
}
