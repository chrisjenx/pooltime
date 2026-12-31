package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import kotlinx.cinterop.ExperimentalForeignApi
import platform.Foundation.NSFileManager
import platform.Foundation.NSTemporaryDirectory
import platform.Foundation.NSURL
import platform.Foundation.writeToURL
import platform.UIKit.UIDocumentPickerViewController

actual val SAVE_LABEL: String = "Save to Files"

@OptIn(ExperimentalForeignApi::class)
@Composable
actual fun rememberFileSave(onSaved: (Saved) -> Unit): (name: String, mime: String, source: SaveSource) -> Unit = remember {
    { name, _, source ->
        val url = when (source) {
            is SaveSource.OnDevice -> NSURL.fileURLWithPath(source.path)
            is SaveSource.Bytes -> {
                val dir = NSTemporaryDirectory() + "saved/"
                NSFileManager.defaultManager.removeItemAtPath(dir, null)
                NSFileManager.defaultManager.createDirectoryAtPath(dir, true, null, null)
                NSURL.fileURLWithPath(dir + name.replace(Regex("""[^\w.\- ]"""), "_").ifBlank { "file" })
                    .takeIf { source.bytes.toNSData().writeToURL(it, atomically = true) }
            }
        }
        if (url == null) {
            onSaved(Saved("Couldn't save $name"))
        } else {
            // A copy goes where the user picks.
            topController()?.presentViewController(
                UIDocumentPickerViewController(forExportingURLs = listOf(url), asCopy = true), animated = true, completion = null,
            )
        }
    }
}
