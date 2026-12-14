package dev.pooltime.core.store

import kotlinx.cinterop.BetaInteropApi
import kotlinx.cinterop.ExperimentalForeignApi
import platform.Foundation.NSCachesDirectory
import platform.Foundation.NSFileManager
import platform.Foundation.NSSearchPathForDirectoriesInDomains
import platform.Foundation.NSString
import platform.Foundation.NSTemporaryDirectory
import platform.Foundation.NSUTF8StringEncoding
import platform.Foundation.NSUserDomainMask
import platform.Foundation.create
import platform.Foundation.stringWithContentsOfFile
import platform.Foundation.writeToFile

@OptIn(ExperimentalForeignApi::class, BetaInteropApi::class)
class IosFileCache : FileCache {
    private val dir: String = run {
        val base = NSSearchPathForDirectoriesInDomains(NSCachesDirectory, NSUserDomainMask, true).first() as String
        "$base/pooltime".also { NSFileManager.defaultManager.createDirectoryAtPath(it, true, null, null) }
    }

    override fun read(name: String): String? = NSString.stringWithContentsOfFile("$dir/$name", NSUTF8StringEncoding, null)

    override fun write(name: String, text: String) {
        NSString.create(string = text).writeToFile("$dir/$name", atomically = true, encoding = NSUTF8StringEncoding, error = null)
    }

    override fun delete(name: String) {
        NSFileManager.defaultManager.removeItemAtPath("$dir/$name", null)
    }

    override fun names(): List<String> =
        NSFileManager.defaultManager.contentsOfDirectoryAtPath(dir, null)?.mapNotNull { it as? String }.orEmpty()

    /** `tmp/shared`, where the file viewer puts what it hands to other apps, and the copies its players play. */
    override fun clearShared() {
        NSFileManager.defaultManager.removeItemAtPath(NSTemporaryDirectory() + "shared", null)
        NSFileManager.defaultManager.removeItemAtPath(dev.pooltime.core.media.IosMediaFiles.mediaDir(), null)
    }
}
