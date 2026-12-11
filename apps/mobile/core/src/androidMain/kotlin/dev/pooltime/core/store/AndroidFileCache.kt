package dev.pooltime.core.store

import android.content.Context
import java.io.File

class AndroidFileCache(context: Context) : FileCache {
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
}
