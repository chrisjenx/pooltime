package dev.pooltime.core.store

/** Small files in the app's private cache (the last snapshot, for an instant start). */
interface FileCache {
    fun read(name: String): String?
    fun write(name: String, text: String)
    fun delete(name: String)

    /** The names of the files kept. */
    fun names(): List<String>

    /** Removes the copies of files handed to other apps (Share, Open with). */
    fun clearShared() {}
}

class MemoryFileCache : FileCache {
    private val files = HashMap<String, String>()
    override fun read(name: String) = files[name]
    override fun write(name: String, text: String) {
        files[name] = text
    }
    override fun delete(name: String) {
        files.remove(name)
    }
    override fun names(): List<String> = files.keys.toList()
}
