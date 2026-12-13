package dev.pooltime.ui.platform

import android.content.ActivityNotFoundException
import android.content.Intent
import android.widget.Toast
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import androidx.compose.ui.platform.LocalContext
import androidx.core.content.FileProvider
import java.io.File

@Composable
actual fun rememberShare(): (String) -> Unit {
    val context = LocalContext.current
    return remember(context) {
        { text ->
            val send = Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, text)
            context.startActivity(Intent.createChooser(send, null).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        }
    }
}

@Composable
actual fun rememberFileHandoff(): (name: String, bytes: ByteArray, mime: String, open: Boolean) -> Unit {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    return remember(context, scope) {
        { name, bytes, mime, open ->
            scope.launch {
                val safe = name.replace(Regex("""[^\w.\- ]"""), "_").ifBlank { "file" }
                // One shared copy at a time: the folder is emptied first. Written off the main thread
                // (files can be 25 MiB).
                val file = try {
                    withContext(Dispatchers.IO) {
                        val dir = File(context.cacheDir, "shared").apply { deleteRecursively(); mkdirs() }
                        File(dir, safe).apply { writeBytes(bytes) }
                    }
                } catch (_: java.io.IOException) {
                    // A full disk, say: tell, don't crash.
                    Toast.makeText(context, "Couldn't prepare $safe to hand over", Toast.LENGTH_SHORT).show()
                    return@launch
                }
                val uri = FileProvider.getUriForFile(context, context.packageName + ".files", file)
                val intent = if (open) {
                    Intent(Intent.ACTION_VIEW).setDataAndType(uri, mime)
                } else {
                    Intent(Intent.ACTION_SEND).setType(mime).putExtra(Intent.EXTRA_STREAM, uri)
                }.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                try {
                    context.startActivity(Intent.createChooser(intent, if (open) "Open $safe with" else null).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                } catch (_: ActivityNotFoundException) {
                    Toast.makeText(context, "No app here opens this kind of file", Toast.LENGTH_SHORT).show()
                }
            }
        }
    }
}
