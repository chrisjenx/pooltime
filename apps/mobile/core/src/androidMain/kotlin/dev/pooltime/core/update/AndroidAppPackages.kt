package dev.pooltime.core.update

import android.content.Context
import android.content.pm.PackageInfo
import android.content.pm.PackageManager
import android.os.Build
import java.io.File
import java.io.FileOutputStream
import java.security.MessageDigest

/** `cacheDir/`[folder] and Android's package manager. */
class AndroidAppPackages(private val context: Context, folder: String = DIR) : AppPackages {
    private val pm = context.packageManager
    private val dir = File(context.cacheDir, folder)

    override val installed: AppPackage by lazy { describe(pm.getPackageInfo(context.packageName, signingFlags(Build.VERSION.SDK_INT)))!! }

    override fun start(): ApkFile {
        check(dir.isDirectory || dir.mkdirs()) { "Couldn't make room for the download" }
        return OnDisk(File(dir, "${System.nanoTime()}.apk")).also { check(it.file.createNewFile()) { "Couldn't make room for the download" } }
    }

    override fun kept(name: String): ApkFile? =
        File(dir, name).takeIf { it.name == name && it.isFile }?.let(::OnDisk)

    override fun clear(name: String?) {
        dir.listFiles()?.forEach { if (it.name != name) it.delete() }
    }

    override fun isInstalled(file: ApkFile): Boolean = runCatching {
        val own = File(context.applicationInfo.sourceDir)
        own.length() == file.size && own.inputStream().buffered().use { a ->
            File(file.path).inputStream().buffered().use { b ->
                val x = ByteArray(1 shl 16)
                val y = ByteArray(1 shl 16)
                var same = true
                while (same) {
                    val n = a.readNBytesInto(x)
                    same = b.readNBytesInto(y) == n && x.contentEquals(y)
                    if (n < x.size) break
                }
                same
            }
        }
    }.getOrDefault(false)

    /** Fills [buf] as far as the stream goes, zeros after it. */
    private fun java.io.InputStream.readNBytesInto(buf: ByteArray): Int {
        var n = 0
        while (n < buf.size) {
            val r = read(buf, n, buf.size - n)
            if (r < 0) break
            n += r
        }
        buf.fill(0, n)
        return n
    }

    // Android checks the signature over the whole file before it answers with the signers.
    override fun read(file: ApkFile): AppPackage? = runCatching {
        val info = pm.getPackageArchiveInfo(file.path, signingFlags(Build.VERSION.SDK_INT)) ?: return null
        // Where the label's resources are.
        info.applicationInfo?.apply { sourceDir = file.path; publicSourceDir = file.path }
        describe(info)
    }.getOrNull()

    @Suppress("DEPRECATION")
    private fun describe(p: PackageInfo?): AppPackage? {
        p ?: return null
        val certs = if (Build.VERSION.SDK_INT >= 28) p.signingInfo?.apkContentsSigners else p.signatures
        return AppPackage(
            id = p.packageName,
            label = p.applicationInfo?.loadLabel(pm)?.toString() ?: p.packageName,
            version = p.versionName ?: "?",
            code = if (Build.VERSION.SDK_INT >= 28) p.longVersionCode else p.versionCode.toLong(),
            signers = certs.orEmpty().map { sha256(it.toByteArray()) }.toSet(),
            past = if (Build.VERSION.SDK_INT >= 28) {
                p.signingInfo?.takeIf { !it.hasMultipleSigners() && it.hasPastSigningCertificates() }
                    ?.signingCertificateHistory.orEmpty().map { sha256(it.toByteArray()) }.toSet()
            } else {
                emptySet()
            },
        )
    }

    private fun sha256(b: ByteArray) = MessageDigest.getInstance("SHA-256").digest(b).joinToString("") { "%02x".format(it) }

    private class OnDisk(val file: File) : ApkFile {
        override val name: String get() = file.name
        override val path: String get() = file.absolutePath
        override val size: Long get() = file.length()

        override fun append(bytes: ByteArray) = FileOutputStream(file, true).use { it.write(bytes) }

        override fun delete() {
            file.delete()
        }
    }

    companion object {
        const val DIR = "updates"

        /** The app's own update, apart from the APKs opened from chats, which are cleared at their own times. */
        const val OWN = "updates-own"

        /**
         * What to ask for to learn who signed a package. The old way too on new versions: Android 9,
         * 10 and 13 only look at a file's signature when asked that way, and otherwise say it has none.
         */
        @Suppress("DEPRECATION")
        internal fun signingFlags(sdk: Int): Int =
            PackageManager.GET_SIGNATURES or (if (sdk >= 28) PackageManager.GET_SIGNING_CERTIFICATES else 0)

        /**
         * Removes downloads from an earlier day at start: the last one is still there after an
         * update. A fresh one may be waiting for the setting that Android stopped the app over.
         */
        fun clearOld(context: Context) {
            val day = System.currentTimeMillis() - 24 * 3_600_000L
            for (dir in listOf(DIR, OWN)) File(context.cacheDir, dir).listFiles()?.forEach { if (it.lastModified() < day) it.delete() }
        }
    }
}
