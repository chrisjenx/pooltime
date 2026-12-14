package dev.pooltime.core.media

import android.content.Context
import java.io.File

/** `cacheDir/media`: private to the app, and the system may clear it when storage runs low. */
class AndroidMediaFiles(context: Context) : MediaFiles {
    private val dir = File(context.cacheDir, DIR)

    override fun write(name: String, bytes: ByteArray): String {
        dir.mkdirs()
        val f = File(dir, name)
        f.writeBytes(bytes)
        return f.absolutePath
    }

    override fun delete(name: String) {
        File(dir, name).delete()
    }

    override fun clear() {
        dir.deleteRecursively()
    }

    companion object {
        const val DIR = "media"
    }
}
