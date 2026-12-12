package dev.pooltime.core.store

import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.net.ServerTrust
import kotlinx.serialization.Serializable

/** Small secrets on the device: Android Keystore-backed on Android, the Keychain on iOS. */
interface SecureStore {
    fun read(key: String): String?
    fun write(key: String, value: String)
    fun delete(key: String)
}

/** A store in memory, for tests and previews. */
class MemoryStore : SecureStore {
    private val map = HashMap<String, String>()
    override fun read(key: String) = map[key]
    override fun write(key: String, value: String) {
        map[key] = value
    }
    override fun delete(key: String) {
        map.remove(key)
    }
}

/** What joining a fleet server leaves on the device. The token is a credential: never log it. */
@Serializable
data class Credentials(
    val server: String,
    /** Lowercase hex SHA-256 of the server certificate's DER: the only certificate trusted. Empty under system trust. */
    val fingerprint: String,
    val token: String,
    val name: String,
    /** `view` or `admin`. */
    val role: String,
    /** `system` for a system-trust join code; absent (records from before it too) means pinned. */
    val trust: String? = null,
) {
    val isAdmin: Boolean get() = role == "admin"

    /** How this server is trusted; anything but an explicit `system` pins [fingerprint]. */
    val serverTrust: ServerTrust
        get() = if (trust == ServerTrust.SYSTEM) ServerTrust.System else ServerTrust.Pinned(fingerprint)

    override fun toString(): String = "Credentials(server=$server, name=$name, role=$role, token=<redacted>)"
}

class CredentialStore(private val store: SecureStore) {
    fun load(): Credentials? = store.read(KEY)?.let {
        runCatching { FleetJson.decodeFromString(Credentials.serializer(), it) }.getOrNull()
    }

    fun save(c: Credentials) = store.write(KEY, FleetJson.encodeToString(Credentials.serializer(), c))

    fun clear() = store.delete(KEY)

    private companion object {
        const val KEY = "fleet.credentials"
    }
}

/** Plain app preferences (not secret), kept in the same store for simplicity. */
class Preferences(private val store: SecureStore) {
    fun get(key: String): String? = store.read("pref.$key")
    fun set(key: String, value: String?) = if (value == null) store.delete("pref.$key") else store.write("pref.$key", value)
}
