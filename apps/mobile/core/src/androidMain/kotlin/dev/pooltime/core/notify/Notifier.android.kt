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
 * Notifications on Android: one channel per [NotifyCategory] (created at start, so the system
 * settings list them), one notification per session, whatever its kind: the app's own (a session
 * that starts waiting while the live stream runs) and the fleet server's data pushes ([remote]),
 * both tagged with the session id so each replaces the last and either can be cleared by the
 * session alone. They stack per group (the profile label, or `pooltime`) under a summary
 * ("3 sessions need you"), as the server keys them.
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
        post(alert.sessionId, NotifyCategory.NeedsInput, NotifyCategory.NeedsInput.channel, alert.title, alert.body, alert.group, alert.profile, silent = false)
    }

    /**
     * A data push from the fleet server (docs/push.md): a `clear` removes, anything else is drawn
     * like the app's own notifications, in the push's channel and group. The caller drops pushes
     * while the app is on screen (D41).
     */
    fun remote(data: Map<String, String>) {
        if (applyClear(this, data)) return
        val category = NotifyCategory.ofKey(data["category"])
        val channel = data["channel"]?.takeIf { c -> NotifyCategory.entries.any { it.channel == c } } ?: category.channel
        val tag = data["session"]?.takeIf { it.isNotBlank() } ?: data["event"]?.takeIf { it.isNotBlank() } ?: DEFAULT_GROUP
        post(
            tag,
            category,
            channel,
            data["title"]?.takeIf { it.isNotBlank() } ?: "pooltime",
            data["body"].orEmpty(),
            data["group"]?.takeIf { it.isNotBlank() } ?: DEFAULT_GROUP,
            data["profile"]?.takeIf { it.isNotBlank() },
            silent = data["silent"] == "true",
            session = data["session"]?.takeIf { it.isNotBlank() },
            // The server words its pushes for a lock screen: no session's name or text unless its owner said so (`include_names`).
            visibility = android.app.Notification.VISIBILITY_PUBLIC,
        )
    }

    private fun post(
        tag: String,
        category: NotifyCategory,
        channel: String,
        title: String,
        body: String,
        group: String,
        profile: String?,
        silent: Boolean,
        session: String? = tag,
        visibility: Int = android.app.Notification.VISIBILITY_PRIVATE,
    ) {
        if (Build.VERSION.SDK_INT >= 33 &&
            context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) return
        val launch = context.packageManager.getLaunchIntentForPackage(context.packageName)
        val open = (if (session != null) Intent(Intent.ACTION_VIEW, Uri.parse("pooltime://session/" + Uri.encode(session))) else Intent(Intent.ACTION_MAIN))
            .setPackage(context.packageName)
            // The app's own activity, so the link never resolves to anything else.
            .apply { launch?.component?.let(::setComponent) }
            .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP)
        val pending = PendingIntent.getActivity(context, tag.hashCode(), open, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        // What a phone that hides private notifications shows of the app's own while it is locked.
        val public = android.app.Notification.Builder(context, channel)
            .setSmallIcon(smallIcon)
            .setContentTitle(publicText(category))
            .setContentIntent(pending)
            .build()
        val n = android.app.Notification.Builder(context, channel)
            .setSmallIcon(smallIcon)
            .setContentTitle(title)
            .setContentText(body)
            // Unfolded it shows all of it: what to do comes last.
            .setStyle(android.app.Notification.BigTextStyle().bigText(body))
            .apply { profile?.let(::setSubText) }
            // Android takes a file's name for an address: "Open link" under "Wants to edit README.md".
            .apply { if (Build.VERSION.SDK_INT >= 29) setAllowSystemGeneratedContextualActions(false) }
            .setCategory(if (category == NotifyCategory.System) android.app.Notification.CATEGORY_STATUS else android.app.Notification.CATEGORY_MESSAGE)
            .setContentIntent(pending)
            .setVisibility(visibility)
            .setPublicVersion(public)
            .setAutoCancel(true)
            .setGroup(group)
            // The new one alerts; the summary posted with it does not (see [summarize]). A silent one
            // (later pushes of one catch-up) alerts neither: only a summary would, and it never does.
            .setGroupAlertBehavior(if (silent) android.app.Notification.GROUP_ALERT_SUMMARY else android.app.Notification.GROUP_ALERT_CHILDREN)
            .build()
        manager.notify(tag, ID, n)
        summarize(group)
    }

    /**
     * The group's summary, counting its notifications; none (or gone) below two. It is re-posted on
     * every change (each clear, too) in a child's channel, which may be high importance: it never
     * alerts itself (only once, and only its children alert), so a new question alerts once.
     */
    private fun summarize(group: String) {
        val children = shown().filter { it.tag != SUMMARY_TAG && it.notification.group == group }
        if (children.size < 2) {
            manager.cancel(SUMMARY_TAG, group.hashCode())
            return
        }
        val summary = android.app.Notification.Builder(context, children.first().notification.channelId)
            .setSmallIcon(smallIcon)
            .setContentTitle(summaryText(children.map { it.notification.channelId }))
            .setGroup(group)
            // A stack folds under it: private, it would hide pushes that a locked phone may show.
            .setVisibility(children.minOf { it.notification.visibility })
            .setGroupSummary(true)
            .setGroupAlertBehavior(android.app.Notification.GROUP_ALERT_CHILDREN)
            .setOnlyAlertOnce(true)
            .setAutoCancel(true)
            .build()
        manager.notify(SUMMARY_TAG, group.hashCode(), summary)
    }

    /** Every group's summary again, and summaries left over from earlier builds (keyed per category). */
    private fun resummarize() {
        val all = shown()
        for (sbn in all) {
            if (sbn.tag == SUMMARY_TAG && sbn.id != sbn.notification.group?.hashCode()) manager.cancel(sbn.tag, sbn.id)
        }
        all.mapNotNullTo(LinkedHashSet()) { it.notification.group }.forEach(::summarize)
    }

    override fun clear(sessionId: String) {
        manager.cancel(LEGACY_TAG, sessionId.hashCode())
        for (sbn in shown()) if (sbn.tag == sessionId) manager.cancel(sbn.tag, sbn.id)
        resummarize()
    }

    override fun clearFinished() {
        for (sbn in shown()) {
            if (sbn.tag != SUMMARY_TAG && sbn.notification.channelId == NotifyCategory.Finished.channel) manager.cancel(sbn.tag, sbn.id)
        }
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

        /** "3 sessions need you" when all of a group's [channels] ask for the owner, else "3 updates". */
        fun summaryText(channels: List<String>): String {
            val needs = setOf(NotifyCategory.NeedsInput.channel, NotifyCategory.Reminder.channel)
            return if (channels.all { it in needs }) "${channels.size} sessions need you" else "${channels.size} updates"
        }

        /** What a locked screen shows instead of a notification's title and text. */
        fun publicText(c: NotifyCategory): String = when (c) {
            NotifyCategory.NeedsInput, NotifyCategory.Reminder -> "A session needs you"
            NotifyCategory.Finished -> "A session finished"
            NotifyCategory.System -> "pooltime"
        }

        /** The tag of the group summaries (their id is the group key's hash). */
        const val SUMMARY_TAG = "group"

        /** Manifest meta-data naming the status-bar icon (Firebase reads it for pushes). */
        private const val ICON_KEY = "com.google.firebase.messaging.default_notification_icon"

        /** The id beside the session-id tag (a push from FCM uses 0 too). */
        private const val ID = 0

        /** Earlier builds tagged with this and used the session id's hash as the id. */
        private const val LEGACY_TAG = "session"
    }
}
