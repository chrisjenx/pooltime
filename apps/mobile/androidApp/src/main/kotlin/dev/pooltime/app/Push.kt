package dev.pooltime.app

import android.content.Context
import com.google.firebase.FirebaseApp
import com.google.firebase.FirebaseOptions
import com.google.firebase.messaging.FirebaseMessaging
import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage
import dev.pooltime.core.DeepLinks
import dev.pooltime.core.push.PushConfig
import dev.pooltime.core.push.PushProvider
import dev.pooltime.core.push.PushTokens
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlin.coroutines.resume

/**
 * Firebase Cloud Messaging (docs/push.md). Firebase comes from `google-services.json` when the app
 * was built with one; otherwise from the public identifiers the fleet server serves
 * (`[fleet.push.android]`), so one APK works with any owner's own Firebase project. Neither: no push.
 */
class FcmPushProvider(private val context: Context) : PushProvider {
    override val platform = "android"

    override suspend fun token(config: PushConfig): String? {
        if (FirebaseApp.getApps(context).isEmpty()) {
            val a = config.android ?: return null
            val options = FirebaseOptions.Builder()
                .setApplicationId(a.appId)
                .setApiKey(a.apiKey)
                .setProjectId(a.projectId)
                .setGcmSenderId(a.senderId)
                .build()
            runCatching { FirebaseApp.initializeApp(context, options) }.getOrElse { return null }
        }
        return suspendCancellableCoroutine { cont ->
            FirebaseMessaging.getInstance().token
                .addOnSuccessListener { cont.resume(it) }
                .addOnFailureListener { cont.resume(null) }
        }
    }
}

/**
 * Receives token rotations and pushes. A push that arrives while the app is in the foreground is
 * dropped: no system notifications while the app is on screen (D41); the list already shows the
 * change. In the background the system shows the push itself (tagged with its session id, so the
 * app can clear it); its tap opens [MainActivity] with the push's data, whose `url` is
 * `pooltime://session/<id>`.
 */
class PooltimeMessagingService : FirebaseMessagingService() {
    override fun onNewToken(token: String) {
        PushTokens.update(token)
    }

    override fun onMessageReceived(message: RemoteMessage) {
        // Only pushes that arrive in the foreground (and data-only ones) come here, and none is
        // shown: the app posts nothing while it is on screen (AppForeground), and in the background
        // the system has already shown the push itself.
    }
}

/** The `url` of a tapped push (FCM puts the data in the launch intent's extras). */
fun pushLink(extras: android.os.Bundle?): String? =
    extras?.getString("url")?.takeIf { DeepLinks.parseSession(it) != null }
