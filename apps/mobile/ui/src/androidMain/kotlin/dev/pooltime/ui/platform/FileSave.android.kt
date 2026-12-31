package dev.pooltime.ui.platform

import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalContext
import dev.pooltime.core.transcript.APK_MIME
import dev.pooltime.core.transcript.isApk
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File
import java.io.OutputStream

actual val SAVE_LABEL: String = "Save to Downloads"

@Composable
actual fun rememberFileSave(onSaved: (Saved) -> Unit): (name: String, mime: String, source: SaveSource) -> Unit {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val said by rememberUpdatedState(onSaved)
    fun save(where: String, name: String, mime: String, to: suspend () -> Uri) = scope.launch {
        val saved = try {
            val uri = withContext(Dispatchers.IO) { to() }
            // An app package is not opened from here: only this app's own update is offered for installing.
            Saved(where, if (isApk(name) || mime == APK_MIME) null else ({ view(context, uri, mime) }))
        } catch (e: CancellationException) {
            throw e
        } catch (_: Exception) {
            // A full disk, say.
            Saved("Couldn't save $name")
        }
        said(saved)
    }
    // Before Android 10 an app can't write to Downloads by itself: the user picks the place.
    var waiting by remember { mutableStateOf<Triple<String, String, SaveSource>?>(null) }
    val pick = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("*/*")) { uri ->
        if (uri == null) {
            waiting = null
            return@rememberLauncherForActivityResult
        }
        val (name, mime, source) = waiting ?: run {
            // The screen was made anew meanwhile (the phone was turned): the file to save is not
            // at hand any more, and an empty one would look like it.
            runCatching { android.provider.DocumentsContract.deleteDocument(context.contentResolver, uri) }
            said(Saved("Couldn't save the file: try again"))
            return@rememberLauncherForActivityResult
        }
        waiting = null
        save("Saved", name, mime) { uri.also { context.contentResolver.openOutputStream(it)!!.use(source::writeTo) } }
    }
    return { name, mime, source ->
        if (Build.VERSION.SDK_INT >= 29) {
            save("Saved to Downloads", name, mime) { download(context, name, mime, source) }
        } else {
            waiting = Triple(name, mime, source)
            runCatching { pick.launch(name) }.onFailure { said(Saved("Couldn't save $name")) }
        }
    }
}

/** A new entry in the phone's Downloads; a name already there gets a number. */
@androidx.annotation.RequiresApi(29)
private fun download(context: Context, name: String, mime: String, source: SaveSource): Uri {
    val resolver = context.contentResolver
    val uri = resolver.insert(
        MediaStore.Downloads.EXTERNAL_CONTENT_URI,
        ContentValues().apply {
            put(MediaStore.Downloads.DISPLAY_NAME, name)
            put(MediaStore.Downloads.MIME_TYPE, mime)
            put(MediaStore.Downloads.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS)
            put(MediaStore.Downloads.IS_PENDING, 1)
        },
    ) ?: error("no Downloads")
    try {
        resolver.openOutputStream(uri)!!.use(source::writeTo)
        resolver.update(uri, ContentValues().apply { put(MediaStore.Downloads.IS_PENDING, 0) }, null, null)
    } catch (e: Exception) {
        // Not half a file.
        runCatching { resolver.delete(uri, null, null) }
        throw e
    }
    return uri
}

private fun SaveSource.writeTo(out: OutputStream) {
    when (this) {
        is SaveSource.Bytes -> out.write(bytes)
        is SaveSource.OnDevice -> File(path).inputStream().use { it.copyTo(out) }
    }
}

private fun view(context: Context, uri: Uri, mime: String) {
    val open = Intent(Intent.ACTION_VIEW).setDataAndType(uri, mime).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
    runCatching { context.startActivity(Intent.createChooser(open, null).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)) }
}
