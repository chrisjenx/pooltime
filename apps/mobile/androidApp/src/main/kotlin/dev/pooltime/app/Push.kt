package dev.pooltime.app

import android.content.Context
import com.google.firebase.FirebaseApp
import com.google.firebase.FirebaseOptions
import com.google.firebase.messaging.FirebaseMessaging
import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage
import dev.pooltime.core.DeepLinks
import dev.pooltime.core.notify.AndroidNotifier
import dev.pooltime.core.notify.AppForeground
import dev.pooltime.core.notify.Notifier
import org.koin.core.context.GlobalContext
import dev.pooltime.core.push.PushConfig
import dev.pooltime.core.push.PushProvider
import dev.pooltime.core.push.PushTokens
import dev.pooltime.core.push.draws
import dev.pooltime.core.repo.SettingsRepository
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
 * Receives token rotations and pushes. This app registers as one that draws its own
 * ([dev.pooltime.core.push.PushCaps.draws]), so the fleet server sends it data-only messages,
 * which come here in the background too: [AndroidNotifier.remote] draws them (one per session,
 * grouped, replaced) or removes them (`clear`). One that arrives while the app is in the foreground
 * is not drawn: no system notifications while the app is on screen (D41); the list already shows
 * the change. A clear is applied either way. A notification message from an older server is drawn
 * by the system itself in the background (tagged with its session id, so the app can clear it);
 * its tap opens [MainActivity] with the push's data, whose `url` is `pooltime://session/<id>`.
 */
class PooltimeMessagingService : FirebaseMessagingService() {
    override fun onNewToken(token: String) {
        PushTokens.update(token)
    }

    override fun onMessageReceived(message: RemoteMessage) {
        val data = message.data
        if (data.isEmpty()) return
        val koin = GlobalContext.getOrNull() ?: return
        val notifier = koin.getOrNull<Notifier>() as? AndroidNotifier ?: return
        val on = koin.getOrNull<SettingsRepository>()?.settings?.value?.notifications != false
        if (!draws(data["event"], AppForeground.visible.value, on)) return
        notifier.remote(data)
    }
}

/** The `url` of a tapped push (FCM puts the data in the launch intent's extras). */
fun pushLink(extras: android.os.Bundle?): String? =
    extras?.getString("url")?.takeIf { DeepLinks.parseSession(it) != null }
