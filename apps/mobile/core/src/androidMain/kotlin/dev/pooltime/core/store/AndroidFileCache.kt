package dev.pooltime.core.store

import android.content.Context
import java.io.File

class AndroidFileCache(private val context: Context) : FileCache {
    private val dir = File(context.cacheDir, "pooltime").apply { mkdirs() }
    override fun read(name: String): String? = runCatching { File(dir, name).takeIf { it.exists() }?.readText() }.getOrNull()
    override fun write(name: String, text: String) {
        runCatching {
            val tmp = File(dir, "$name.tmp")
            tmp.writeText(text)
            tmp.renameTo(File(dir, name))
        }
    }
    override fun delete(name: String) {
        File(dir, name).delete()
    }
    override fun names(): List<String> = dir.list()?.toList().orEmpty()

    /**
     * `cacheDir/shared`, where the file viewer puts what it hands to other apps (`FileProvider`),
     * and `cacheDir/media`, the copies its players play.
     */
    override fun clearShared() {
        File(context.cacheDir, "shared").deleteRecursively()
        File(context.cacheDir, dev.pooltime.core.media.AndroidMediaFiles.DIR).deleteRecursively()
    }
}
