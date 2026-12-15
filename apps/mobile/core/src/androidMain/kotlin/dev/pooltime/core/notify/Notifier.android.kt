package dev.pooltime.core.notify

import android.Manifest
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build

/**
 * Local notifications on Android: one channel, one notification per waiting session. Each is
 * tagged with its session id, as the fleet server tags its pushes, so the two replace each other
 * and either can be cleared by the session alone.
 */
class AndroidNotifier(private val context: Context) : Notifier {
    private val manager = context.getSystemService(NotificationManager::class.java)

    /** The app's status-bar icon: the one its manifest gives Firebase for pushes, so local
     *  notifications and pushes look alike. The system chat bubble only if the app has none. */
    private val smallIcon: Int = runCatching {
        context.packageManager.getApplicationInfo(context.packageName, PackageManager.GET_META_DATA)
            .metaData?.getInt(ICON_KEY, 0) ?: 0
    }.getOrDefault(0).takeIf { it != 0 } ?: android.R.drawable.stat_notify_chat

    init {
        manager.createNotificationChannel(
            NotificationChannel(CHANNEL, "Sessions waiting for you", NotificationManager.IMPORTANCE_HIGH).apply {
                description = "A Claude Code session asks a question or waits for approval"
            },
        )
    }

    override fun waiting(alert: WaitingAlert) {
        if (Build.VERSION.SDK_INT >= 33 &&
            context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) return
        val open = Intent(Intent.ACTION_VIEW, Uri.parse("pooltime://session/" + Uri.encode(alert.sessionId)))
            .setPackage(context.packageName)
            // The app's own activity, so the link never resolves to anything else.
            .apply { context.packageManager.getLaunchIntentForPackage(context.packageName)?.component?.let(::setComponent) }
            .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP)
        val pending = PendingIntent.getActivity(context, alert.sessionId.hashCode(), open, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        // On a locked screen only "A session needs you" shows; the name and question need unlocking.
        val public = android.app.Notification.Builder(context, CHANNEL)
            .setSmallIcon(smallIcon)
            .setContentTitle("A session needs you")
            .setContentIntent(pending)
            .build()
        val n = android.app.Notification.Builder(context, CHANNEL)
            .setSmallIcon(smallIcon)
            .setContentTitle(alert.title)
            .setContentText(alert.body)
            .setCategory(android.app.Notification.CATEGORY_MESSAGE)
            .setContentIntent(pending)
            .setVisibility(android.app.Notification.VISIBILITY_PRIVATE)
            .setPublicVersion(public)
            .setAutoCancel(true)
            .build()
        manager.notify(alert.sessionId, ID, n)
    }

    override fun clear(sessionId: String) {
        manager.cancel(LEGACY_TAG, sessionId.hashCode())
        for (sbn in shown()) if (sbn.tag == sessionId) manager.cancel(sbn.tag, sbn.id)
    }

    override fun clearAllBut(waiting: Set<String>) {
        val legacy = waiting.map { it.hashCode() }.toSet()
        for (sbn in shown()) {
            val keep = if (sbn.tag == LEGACY_TAG) sbn.id in legacy else sbn.tag in waiting
            if (!keep) manager.cancel(sbn.tag, sbn.id)
        }
    }

    private fun shown() = runCatching { manager.activeNotifications.toList() }.getOrDefault(emptyList())

    private companion object {
        const val CHANNEL = "waiting"

        /** Manifest meta-data naming the status-bar icon (Firebase reads it for pushes). */
        const val ICON_KEY = "com.google.firebase.messaging.default_notification_icon"

        /** The id beside the session-id tag (a push from FCM uses 0 too). */
        const val ID = 0

        /** Earlier builds tagged with this and used the session id's hash as the id. */
        const val LEGACY_TAG = "session"
    }
}
