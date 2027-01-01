package dev.pooltime.core.push

import dev.pooltime.core.net.ApiError
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.repo.NotificationPrefs
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.SettingsRepository
import dev.pooltime.core.store.Preferences
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

/** Public Firebase client identifiers for Android, served by the fleet server (`[fleet.push.android]`). */
@Serializable
data class AndroidFirebase(
    @SerialName("app_id") val appId: String,
    @SerialName("api_key") val apiKey: String,
    @SerialName("project_id") val projectId: String,
    @SerialName("sender_id") val senderId: String,
)

/** `GET /fleet/v1/push`. */
@Serializable
data class PushConfig(
    val enabled: Boolean = false,
    val events: List<String> = emptyList(),
    val android: AndroidFirebase? = null,
    val registered: Int = 0,
)

/**
 * The platform's push: Firebase Cloud Messaging on Android (with or without `google-services.json`),
 * Firebase through the Xcode project on iOS when it was built with it. Inert when not configured.
 */
interface PushProvider {
    /** `android` or `ios`, as the server expects. */
    val platform: String

    /** The device's push token, initialising Firebase from [config] if the build has no config; null when push cannot work here. */
    suspend fun token(config: PushConfig): String?

    /** What the app does with pushes, sent with its settings ([PushCaps]). */
    val caps: PushCaps get() = PushCaps(draws = platform == "android", clears = true)
}

/**
 * What this app does with pushes, told to the server with its notification settings (`prefs`):
 * [draws] its own notifications from data-only messages (Android: grouped, replaced, removed in the
 * background), and [clears] them on a `clear` message. Older apps send neither and get today's
 * messages.
 */
data class PushCaps(val draws: Boolean, val clears: Boolean)

/** The `prefs` object of `push/register` and `push/prefs`: the settings, with [caps] if given. */
fun pushPrefsJson(prefs: NotificationPrefs, caps: PushCaps?): kotlinx.serialization.json.JsonObject {
    val base = FleetJson.encodeToJsonElement(NotificationPrefs.serializer(), prefs) as kotlinx.serialization.json.JsonObject
    if (caps == null) return base
    return kotlinx.serialization.json.JsonObject(
        base + mapOf(
            "draws" to kotlinx.serialization.json.JsonPrimitive(caps.draws),
            "clears" to kotlinx.serialization.json.JsonPrimitive(caps.clears),
        ),
    )
}

/**
 * Whether the server kept what was sent: it echoed settings ([echoed] not null) and, with [caps],
 * the same `draws` and `clears` (absent reads as false, as the server leaves out a false one).
 */
fun keptAll(echoed: kotlinx.serialization.json.JsonObject?, caps: PushCaps?): Boolean {
    if (echoed == null) return false
    if (caps == null) return true
    fun flag(key: String) = (echoed[key] as? kotlinx.serialization.json.JsonPrimitive)?.content == "true"
    return flag("draws") == caps.draws && flag("clears") == caps.clears
}

/**
 * Whether a push of this kind is drawn here: none while the app is on the screen ([visible]) or with notifications
 * off, which the server may not know yet. A `clear` always counts.
 */
fun draws(event: String?, visible: Boolean, on: Boolean): Boolean = event == "clear" || on && !visible

/** No push on this build (and in tests by default). */
object NoPush : PushProvider {
    override val platform = "none"
    override suspend fun token(config: PushConfig): String? = null
}

/** A token the platform hands over outside a request (Firebase rotating it, the iOS delegate). */
object PushTokens {
    internal val flow = MutableStateFlow<String?>(null)
    val token: StateFlow<String?> = flow.asStateFlow()

    fun update(token: String) {
        if (token.isNotBlank()) flow.value = token
    }
}

/** What the Settings screen shows about push. */
sealed interface PushStatus {
    data object Off : PushStatus

    /** The fleet server has no `[fleet.push]` (or it is off). */
    data object ServerOff : PushStatus

    /** The fleet server predates remote push (no `/fleet/v1/push`): not an error, just no push. */
    data object ServerTooOld : PushStatus

    /** This build/device has no Firebase (no config file, no identifiers from the server). */
    data object Unavailable : PushStatus
    data object Registered : PushStatus
    data class Failed(val message: String) : PushStatus
}

/**
 * Keeps this device's push token registered with the fleet server (D59): while joined and with
 * notifications on, it asks the server for its push config, gets a token from the platform and
 * registers it with the notification settings (again when the token changes or the device joins
 * another server; a settings change alone goes to `push/prefs`); turning
 * notifications off unregisters, and so does leaving the fleet ([unregisterNow], before the token
 * is forgotten). The last registration is remembered so a restart does not re-register.
 */
class PushRegistrar(
    private val connection: ConnectionRepository,
    private val settings: SettingsRepository,
    private val prefs: Preferences,
    private val provider: PushProvider,
    private val scope: CoroutineScope,
    /** Tokens the platform hands over (Firebase rotation, the iOS delegate); a local flow in tests. */
    private val tokens: MutableStateFlow<String?> = PushTokens.flow,
) {
    private val _status = MutableStateFlow<PushStatus>(PushStatus.Off)
    val status: StateFlow<PushStatus> = _status.asStateFlow()
    private val lock = Mutex()
    private var job: Job? = null

    fun start() {
        if (job != null) return
        job = scope.launch {
            combine(connection.credentials, settings.settings, tokens) { c, s, t -> Watched(c?.server, s.notifications, s.notify, t) }
                .distinctUntilChanged()
                .collect { sync(it.server, it.on) }
        }
    }

    /** Bring the server in line with the current state; public for "Try again" and tests. */
    suspend fun sync(server: String? = connection.credentials.value?.server, on: Boolean = settings.settings.value.notifications) = lock.withLock {
        val api = connection.api()
        if (server == null || api == null) {
            _status.value = PushStatus.Off
            return@withLock
        }
        try {
            if (!on) {
                registered()?.let { (srv, token) -> if (srv == server) api.pushUnregister(token) }
                prefs.set(KEY, null)
                prefs.set(SENT, null)
                _status.value = PushStatus.Off
                return@withLock
            }
            val config = try {
                api.pushConfig()
            } catch (e: ApiError.Server) {
                if (e.status != 404) throw e
                // An older server: notifications still work while the app is open.
                _status.value = PushStatus.ServerTooOld
                return@withLock
            }
            val token = tokens.value ?: provider.token(config)
            if (token == null) {
                _status.value = PushStatus.Unavailable
                return@withLock
            }
            tokens.value = token
            val notify = settings.settings.value.notify
            val caps = provider.caps
            // With the capabilities: an app upgraded to draw its own sends them once.
            val sent = pushPrefsJson(notify, caps).toString()
            // The server knows no device of this view (it lost or dropped the token, say): register
            // again even if this device remembers doing so.
            if (registered() != server to token || config.registered == 0) {
                // A token registered elsewhere (another server, or before a rotation) is replaced.
                registered()?.let { (srv, old) -> if (srv == server && old != token) runCatching { api.pushUnregister(old) } }
                val echoed = api.pushRegister(token, provider.platform, notify, caps)
                prefs.set(KEY, "$server\n$token")
                prefs.set(SENT, if (keptAll(echoed, caps)) sent else null)
            } else if (prefs.get(SENT) != sent) {
                // Settings changed (or were never kept: an app upgraded from before them, or a
                // server from before them, which may have been upgraded since).
                val echoed = try {
                    api.pushPrefs(token, notify, caps)
                } catch (e: ApiError.Server) {
                    if (e.status != 404) throw e
                    // The server does not know this device after all (or has no `push/prefs`):
                    // register it afresh.
                    api.pushRegister(token, provider.platform, notify, caps)
                }
                // A server from before the capabilities keeps the settings but drops them: not
                // marked as sent, so they go again (next start), and are kept once it upgrades.
                prefs.set(SENT, if (keptAll(echoed, caps)) sent else null)
            }
            _status.value = if (config.enabled) PushStatus.Registered else PushStatus.ServerOff
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            _status.value = PushStatus.Failed(e.message ?: "could not register for notifications")
        }
    }

    /** The connection is there again: what couldn't be told the server goes now. */
    suspend fun retry() {
        if (_status.value is PushStatus.Failed) sync()
    }

    /** Leaving the fleet: tell the server to forget this device's token while the token still works. */
    suspend fun unregisterNow() = lock.withLock {
        val api = connection.api()
        registered()?.let { (_, token) -> runCatching { api?.pushUnregister(token) } }
        prefs.set(KEY, null)
        prefs.set(SENT, null)
        _status.value = PushStatus.Off
    }

    /** Whether the server has this device to push to. */
    fun isRegistered(): Boolean = registered() != null

    private data class Watched(val server: String?, val on: Boolean, val notify: NotificationPrefs, val token: String?)

    private fun registered(): Pair<String, String>? =
        prefs.get(KEY)?.split('\n')?.takeIf { it.size == 2 }?.let { it[0] to it[1] }

    private companion object {
        const val KEY = "push.registered"

        /**
         * The notification settings the server last kept for this device: set only when `push/prefs`
         * answered 200 or `push/register` echoed them (a server that ignores them never marks them).
         */
        const val SENT = "push.prefs"
    }
}
