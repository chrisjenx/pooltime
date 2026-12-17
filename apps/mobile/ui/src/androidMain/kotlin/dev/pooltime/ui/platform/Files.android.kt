package dev.pooltime.ui.platform

import android.content.ContentResolver
import android.content.Context
import android.net.Uri
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.runtime.Composable
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.platform.LocalContext
import dev.pooltime.core.upload.ByteReader
import dev.pooltime.core.upload.DEFAULT_MIME
import dev.pooltime.core.upload.UploadSource
import java.io.InputStream

@Composable
actual fun rememberFilePicker(onPicked: (UploadSource) -> Unit): (() -> Unit)? {
    val context = LocalContext.current
    val picked = rememberUpdatedState(onPicked)
    val launcher = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null) contentUploadSource(context, uri)?.let { picked.value(it) }
    }
    return { launcher.launch(arrayOf("*/*")) }
}

/**
 * A picked or shared file ([uri]) to upload: its name, type and size as the providing app says
 * (a quick query, no bytes read), read as a stream when uploaded. Null when the file can't be
 * looked up at all.
 */
fun contentUploadSource(context: Context, uri: Uri): UploadSource? = runCatching {
    val resolver = context.applicationContext.contentResolver
    var name: String? = null
    var size: Long? = null
    resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use { c ->
        if (c.moveToFirst()) {
            c.getColumnIndex(OpenableColumns.DISPLAY_NAME).takeIf { it >= 0 && !c.isNull(it) }?.let { name = c.getString(it) }
            c.getColumnIndex(OpenableColumns.SIZE).takeIf { it >= 0 && !c.isNull(it) }?.let { size = c.getLong(it) }
        }
    }
    val fileName = name?.takeIf { it.isNotBlank() } ?: uri.lastPathSegment?.substringAfterLast('/')?.takeIf { it.isNotBlank() } ?: "file"
    val mime = resolver.getType(uri)
        ?: MimeTypeMap.getSingleton().getMimeTypeFromExtension(fileName.substringAfterLast('.', "").lowercase())
        ?: DEFAULT_MIME
    ContentSource(resolver, uri, fileName, mime, size?.takeIf { it >= 0 })
}.getOrNull()

private class ContentSource(
    private val resolver: ContentResolver,
    private val uri: Uri,
    override val name: String,
    override val mime: String,
    override val size: Long?,
) : UploadSource {
    override fun open(): ByteReader {
        val input: InputStream = resolver.openInputStream(uri) ?: error("can't open $name")
        return object : ByteReader {
            override fun read(buf: ByteArray, off: Int, len: Int): Int = input.read(buf, off, len)
            override fun skip(n: Long): Long = input.skip(n)
            override fun close() = input.close()
        }
    }
}
