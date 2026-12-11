package dev.pooltime.core.notify

import platform.UserNotifications.UNAuthorizationOptionAlert
import platform.UserNotifications.UNAuthorizationOptionBadge
import platform.UserNotifications.UNAuthorizationOptionSound
import platform.UserNotifications.UNMutableNotificationContent
import platform.UserNotifications.UNNotificationCategory
import platform.UserNotifications.UNNotificationRequest
import platform.UserNotifications.UNNotificationSound
import platform.UserNotifications.UNUserNotificationCenter

/**
 * Local notifications on iOS. Permission is asked the first time one is needed. The Swift shell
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
                setThreadIdentifier("waiting")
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
        center.removeDeliveredNotificationsWithIdentifiers(listOf(id(sessionId)))
    }

    private fun id(sessionId: String) = "session-$sessionId"

    private companion object {
        const val CATEGORY = "waiting"
    }
}
