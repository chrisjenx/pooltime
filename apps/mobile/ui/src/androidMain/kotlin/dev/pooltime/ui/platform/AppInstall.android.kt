package dev.pooltime.ui.platform

import android.content.Context
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.net.Uri
import android.provider.Settings
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.platform.LocalContext
import androidx.core.content.FileProvider
import dev.pooltime.core.transcript.APK_MIME
import java.io.File

@Composable
actual fun appVersion(): String {
    val context = LocalContext.current
    return remember(context) {
        runCatching { context.packageManager.getPackageInfo(context.packageName, 0).versionName }.getOrNull() ?: "?"
    }
}

@Composable
actual fun rememberAppInstaller(): AppInstaller? {
    val context = LocalContext.current
    return remember(context) { AndroidInstaller(context) }
}

private class AndroidInstaller(private val context: Context) : AppInstaller {
    override fun allowed(): Boolean = context.packageManager.canRequestPackageInstalls()

    override fun openSetting() {
        val own = Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:" + context.packageName))
        // Some devices only have the list of apps.
        if (!start(own)) start(Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES))
    }

    override fun install(path: String): Boolean {
        val uri = FileProvider.getUriForFile(context, context.packageName + ".files", File(path))
        val view = Intent(Intent.ACTION_VIEW).setDataAndType(uri, APK_MIME).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        // The system's installer, not another app that says it opens APKs (a file manager).
        val system = context.packageManager.queryIntentActivities(view, PackageManager.MATCH_SYSTEM_ONLY)
            .map { it.activityInfo }
            .firstOrNull { it.applicationInfo.flags and ApplicationInfo.FLAG_SYSTEM != 0 } ?: return false
        return start(view.setPackage(system.packageName))
    }

    private fun start(intent: Intent) =
        runCatching { context.startActivity(intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)) }.isSuccess
}
