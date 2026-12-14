package dev.pooltime.core.media

import kotlinx.cinterop.BetaInteropApi
import kotlinx.cinterop.ExperimentalForeignApi
import kotlinx.cinterop.addressOf
import kotlinx.cinterop.usePinned
import platform.Foundation.NSCachesDirectory
import platform.Foundation.NSData
import platform.Foundation.NSFileManager
import platform.Foundation.NSSearchPathForDirectoriesInDomains
import platform.Foundation.NSUserDomainMask
import platform.Foundation.create
import platform.Foundation.writeToFile

/** `Caches/media`: private to the app, and the system may clear it when storage runs low. */
@OptIn(ExperimentalForeignApi::class, BetaInteropApi::class)
class IosMediaFiles : MediaFiles {
    private val dir: String = mediaDir()

    override fun write(name: String, bytes: ByteArray): String {
        NSFileManager.defaultManager.createDirectoryAtPath(dir, true, null, null)
        val path = "$dir/$name"
        val data = if (bytes.isEmpty()) NSData() else bytes.usePinned { NSData.create(bytes = it.addressOf(0), length = bytes.size.toULong()) }
        check(data.writeToFile(path, atomically = true)) { "could not write a copy to play" }
        return path
    }

    override fun delete(name: String) {
        NSFileManager.defaultManager.removeItemAtPath("$dir/$name", null)
    }

    override fun clear() {
        NSFileManager.defaultManager.removeItemAtPath(dir, null)
    }

    companion object {
        fun mediaDir(): String =
            (NSSearchPathForDirectoriesInDomains(NSCachesDirectory, NSUserDomainMask, true).first() as String) + "/media"
    }
}
