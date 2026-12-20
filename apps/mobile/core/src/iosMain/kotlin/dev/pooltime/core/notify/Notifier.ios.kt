package dev.pooltime.core.notify

import platform.UserNotifications.UNAuthorizationOptionAlert
import platform.UserNotifications.UNAuthorizationOptionBadge
import platform.UserNotifications.UNAuthorizationOptionSound
import platform.UserNotifications.UNMutableNotificationContent
import platform.UserNotifications.UNNotification
import platform.UserNotifications.UNNotificationCategory
import platform.UserNotifications.UNNotificationRequest
import platform.UserNotifications.UNNotificationSound
import platform.UserNotifications.UNUserNotificationCenter

/**
 * Local notifications on iOS, threaded per group (profile label or `pooltime`) like the server's pushes (whose
 * interruption level the server sets: Finished is passive). Permission is asked the first time one is needed. The Swift shell
 * sets the notification-centre delegate that shows banners while the app is in the foreground and
 * opens `pooltime://session/<id>` on tap.
 */
class IosNotifier : Notifier {
    private val center = UNUserNotificationCenter.currentNotificationCenter()
    private var asked = false

    init {
        // With previews hidden (the default on a locked iPhone), the banner reads only this.
        center.setNotificationCategories(
            setOf(
                UNNotificationCategory.categoryWithIdentifier(
                    CATEGORY,
                    actions = emptyList<Any>(),
                    intentIdentifiers = emptyList<Any>(),
                    hiddenPreviewsBodyPlaceholder = "A session needs you",
                    options = 0u,
                ),
            ),
        )
    }

    override fun waiting(alert: WaitingAlert) {
        val post = {
            val content = UNMutableNotificationContent().apply {
                setTitle(alert.title)
                setBody(alert.body)
                setSound(UNNotificationSound.defaultSound)
                // Stacks with the server's pushes for the same profile (their APNs thread-id).
                setThreadIdentifier(alert.group)
                alert.profile?.let { setSubtitle(it) }
                setCategoryIdentifier(CATEGORY)
                setUserInfo(mapOf<Any?, Any?>("session" to alert.sessionId))
            }
            center.addNotificationRequest(UNNotificationRequest.requestWithIdentifier(id(alert.sessionId), content, null), null)
        }
        if (asked) {
            post()
        } else {
            center.requestAuthorizationWithOptions(UNAuthorizationOptionAlert or UNAuthorizationOptionSound or UNAuthorizationOptionBadge) { granted, _ ->
                asked = true
                if (granted) post()
            }
        }
    }

    override fun clear(sessionId: String) {
        // A remote push's identifier is its apns-collapse-id: the session id.
        center.removeDeliveredNotificationsWithIdentifiers(listOf(id(sessionId), sessionId))
    }

    override fun clearAllBut(waiting: Set<String>) {
        center.getDeliveredNotificationsWithCompletionHandler { delivered ->
            val gone = delivered.orEmpty().mapNotNull { it as? UNNotification }
                .filter { (it.request.content.userInfo["session"] as? String) !in waiting }
                .map { it.request.identifier }
            if (gone.isNotEmpty()) center.removeDeliveredNotificationsWithIdentifiers(gone)
        }
    }

    override fun clearFinished() {
        center.getDeliveredNotificationsWithCompletionHandler { delivered ->
            val gone = delivered.orEmpty().mapNotNull { it as? UNNotification }
                .filter {
                    // A push carries its category in its data; older servers threaded by category.
                    it.request.content.userInfo["category"] == NotifyCategory.Finished.key ||
                        it.request.content.threadIdentifier == NotifyCategory.Finished.key
                }
                .map { it.request.identifier }
            if (gone.isNotEmpty()) center.removeDeliveredNotificationsWithIdentifiers(gone)
        }
    }

    private fun id(sessionId: String) = "session-$sessionId"

    private companion object {
        const val CATEGORY = "waiting"
    }
}
