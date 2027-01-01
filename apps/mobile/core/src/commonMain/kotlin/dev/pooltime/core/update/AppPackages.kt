package dev.pooltime.core.update

/**
 * What an app package (an APK, or the app installed) says it is. [signers] are the SHA-256
 * fingerprints of the certificates it is signed with now; empty when it has no valid signature.
 * [past] are those of the older keys that handed over to it (Android's key rotation), which Android
 * has checked: each signed the next one's certificate.
 */
data class AppPackage(
    val id: String,
    val label: String,
    val version: String,
    val code: Long,
    val signers: Set<String>,
    val past: Set<String> = emptySet(),
)

/** Whether a downloaded APK may be offered for installing over the app that runs. */
sealed interface ApkVerdict {
    /** This app, signed with the same key (or one the installed app's key handed over to), and not older. */
    data class Update(val apk: AppPackage) : ApkVerdict

    /** The very file that is installed. */
    data class Same(val apk: AppPackage) : ApkVerdict

    /** Not an APK Android can read, or not all of it. */
    data object Damaged : ApkVerdict

    data class OtherApp(val apk: AppPackage) : ApkVerdict

    /** Says it is this app, but someone else's key signed it (or none did). */
    data class OtherKey(val apk: AppPackage) : ApkVerdict

    /** Android never puts an older version over a newer one. */
    data class Older(val apk: AppPackage) : ApkVerdict
}

/**
 * Only this app, signed with exactly the keys of the one installed, and not older, is an update; or
 * signed with a newer key that the installed one's handed over to.
 * Android checks the same again when it installs; asking here first means nothing else is ever
 * offered, and a refusal comes in plain words.
 */
fun judge(apk: AppPackage?, installed: AppPackage, same: Boolean = false): ApkVerdict = when {
    apk == null -> ApkVerdict.Damaged
    apk.id != installed.id -> ApkVerdict.OtherApp(apk)
    !follows(apk, installed) -> ApkVerdict.OtherKey(apk)
    apk.code < installed.code -> ApkVerdict.Older(apk)
    same -> ApkVerdict.Same(apk)
    else -> ApkVerdict.Update(apk)
}

private fun follows(apk: AppPackage, installed: AppPackage): Boolean =
    apk.signers.isNotEmpty() && (apk.signers == installed.signers || installed.signers.singleOrNull() in apk.past)

/**
 * The platform's side of updating the app from an APK: the app installed, and an app-private folder
 * for downloads. Android only; where there is none (iOS) an APK is a file like any other.
 */
interface AppPackages {
    val installed: AppPackage

    /** A new, empty download. */
    fun start(): ApkFile

    /** A download made earlier, by its [ApkFile.name]; null when it is gone. */
    fun kept(name: String): ApkFile?

    /** Removes every download but [name]: those of an app that was stopped. */
    fun clear(name: String?)

    /** What the file is, its signature checked over the whole of it; null when it is no valid APK. */
    fun read(file: ApkFile): AppPackage?

    /** Whether the file is, byte for byte, the app installed. */
    fun isInstalled(file: ApkFile): Boolean
}

/** A download in the app-private folder. */
interface ApkFile {
    val name: String
    val path: String
    val size: Long

    fun append(bytes: ByteArray)

    fun delete()
}
