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
 * Local notifications on Android: one channel per [NotifyCategory] (created at start, so the
 * system settings list them and the server's pushes land in them), one notification per waiting
 * session. Each is tagged with its session id, as the fleet server tags its pushes, so the two
 * replace each other and either can be cleared by the session alone. The app's notifications
 * stack per category under a summary ("3 sessions need you").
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
        createChannels(manager)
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
        val category = NotifyCategory.NeedsInput
        val pending = PendingIntent.getActivity(context, alert.sessionId.hashCode(), open, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        // On a locked screen only "A session needs you" shows; the name and question need unlocking.
        val public = android.app.Notification.Builder(context, category.channel)
            .setSmallIcon(smallIcon)
            .setContentTitle("A session needs you")
            .setContentIntent(pending)
            .build()
        val n = android.app.Notification.Builder(context, category.channel)
            .setSmallIcon(smallIcon)
            .setContentTitle(alert.title)
            .setContentText(alert.body)
            .setCategory(android.app.Notification.CATEGORY_MESSAGE)
            .setContentIntent(pending)
            .setVisibility(android.app.Notification.VISIBILITY_PRIVATE)
            .setPublicVersion(public)
            .setAutoCancel(true)
            .setGroup(category.key)
            // The question alerts; the summary posted with it does not (see [summarize]).
            .setGroupAlertBehavior(android.app.Notification.GROUP_ALERT_CHILDREN)
            .build()
        manager.notify(alert.sessionId, ID, n)
        summarize(category)
    }

    /**
     * The group's summary, counting its notifications; none (or gone) below two. It is re-posted on
     * every change (each clear, too) in the category's channel, which may be high importance: it
     * never alerts itself (only once, and only its children alert), so a new question alerts once.
     */
    private fun summarize(category: NotifyCategory) {
        val n = shown().count { it.tag != SUMMARY_TAG && it.notification.group == category.key }
        if (n < 2) {
            manager.cancel(SUMMARY_TAG, category.ordinal)
            return
        }
        val summary = android.app.Notification.Builder(context, category.channel)
            .setSmallIcon(smallIcon)
            .setContentTitle(summaryText(category, n))
            .setGroup(category.key)
            .setGroupSummary(true)
            .setGroupAlertBehavior(android.app.Notification.GROUP_ALERT_CHILDREN)
            .setOnlyAlertOnce(true)
            .setAutoCancel(true)
            .build()
        manager.notify(SUMMARY_TAG, category.ordinal, summary)
    }

    private fun resummarize() = NotifyCategory.entries.forEach(::summarize)

    override fun clear(sessionId: String) {
        manager.cancel(LEGACY_TAG, sessionId.hashCode())
        for (sbn in shown()) if (sbn.tag == sessionId) manager.cancel(sbn.tag, sbn.id)
        resummarize()
    }

    override fun clearAllBut(waiting: Set<String>) {
        val legacy = waiting.map { it.hashCode() }.toSet()
        for (sbn in shown()) {
            val keep = when (sbn.tag) {
                SUMMARY_TAG -> true
                LEGACY_TAG -> sbn.id in legacy
                else -> sbn.tag in waiting
            }
            if (!keep) manager.cancel(sbn.tag, sbn.id)
        }
        resummarize()
    }

    private fun shown() = runCatching { manager.activeNotifications.toList() }.getOrDefault(emptyList())

    companion object {
        /** One channel per category. Needs you keeps the `waiting` channel earlier builds made
         *  (an existing channel keeps the importance the user gave it; only its name changes). */
        fun createChannels(manager: NotificationManager) {
            manager.createNotificationChannels(
                NotifyCategory.entries.map { c ->
                    NotificationChannel(c.channel, c.label, importance(c)).apply { description = c.description }
                },
            )
        }

        /** Needs you and Reminders interrupt; Finished is silent, in the shade only. */
        fun importance(c: NotifyCategory): Int = when (c) {
            NotifyCategory.NeedsInput, NotifyCategory.Reminder -> NotificationManager.IMPORTANCE_HIGH
            NotifyCategory.Finished -> NotificationManager.IMPORTANCE_LOW
            NotifyCategory.System -> NotificationManager.IMPORTANCE_DEFAULT
        }

        fun summaryText(c: NotifyCategory, n: Int): String = when (c) {
            NotifyCategory.NeedsInput -> "$n sessions need you"
            NotifyCategory.Reminder -> "$n sessions still need you"
            NotifyCategory.Finished -> "$n sessions finished"
            NotifyCategory.System -> "$n notifications"
        }

        /** The tag of the group summaries (their id is the category's ordinal). */
        const val SUMMARY_TAG = "group"

        /** Manifest meta-data naming the status-bar icon (Firebase reads it for pushes). */
        private const val ICON_KEY = "com.google.firebase.messaging.default_notification_icon"

        /** The id beside the session-id tag (a push from FCM uses 0 too). */
        private const val ID = 0

        /** Earlier builds tagged with this and used the session id's hash as the id. */
        private const val LEGACY_TAG = "session"
    }
}
