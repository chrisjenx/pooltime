package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import kotlinx.cinterop.BetaInteropApi
import kotlinx.cinterop.ExperimentalForeignApi
import kotlinx.cinterop.addressOf
import kotlinx.cinterop.usePinned
import platform.Foundation.NSData
import platform.Foundation.NSFileManager
import platform.Foundation.NSTemporaryDirectory
import platform.Foundation.NSURL
import platform.Foundation.create
import platform.Foundation.writeToURL
import platform.UIKit.UIActivityViewController
import platform.UIKit.UIApplication

private fun present(items: List<Any>) {
    var vc = UIApplication.sharedApplication.keyWindow?.rootViewController
    while (vc?.presentedViewController != null) vc = vc.presentedViewController
    vc?.presentViewController(UIActivityViewController(items, null), animated = true, completion = null)
}

@Composable
actual fun rememberShare(): (String) -> Unit = remember {
    { text -> present(listOf(text)) }
}

@OptIn(ExperimentalForeignApi::class, BetaInteropApi::class)
@Composable
actual fun rememberFileHandoff(): (name: String, bytes: ByteArray, mime: String, open: Boolean) -> Unit = remember {
    { name, bytes, _, _ ->
        // The share sheet offers both "Open in…" apps and sharing.
        val dir = NSTemporaryDirectory() + "shared/"
        NSFileManager.defaultManager.removeItemAtPath(dir, null)
        NSFileManager.defaultManager.createDirectoryAtPath(dir, true, null, null)
        val safe = name.replace(Regex("""[^\w.\- ]"""), "_").ifBlank { "file" }
        val url = NSURL.fileURLWithPath(dir + safe)
        val data = if (bytes.isEmpty()) NSData() else bytes.usePinned { NSData.create(bytes = it.addressOf(0), length = bytes.size.toULong()) }
        if (data.writeToURL(url, atomically = true)) present(listOf(url))
    }
}
