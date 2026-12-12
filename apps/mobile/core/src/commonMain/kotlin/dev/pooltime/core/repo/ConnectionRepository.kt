package dev.pooltime.core.repo

import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.JoinCode
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/** Makes a [FleetApi] for a server, trusting only the certificate [fingerprint] (empty: system trust, from a
 *  system-trust join code); `token` null for join. */
fun interface FleetApiFactory {
    fun create(server: String, fingerprint: String, token: String?): FleetApi
}

/** The device's membership of one fleet: joining, the stored credentials, leaving. */
class ConnectionRepository(
    private val store: CredentialStore,
    private val factory: FleetApiFactory,
) {
    private val _credentials = MutableStateFlow(store.load())
    val credentials: StateFlow<Credentials?> = _credentials.asStateFlow()

    private var cached: Pair<Credentials, FleetApi>? = null

    /** The API for the current credentials, or null before joining. */
    fun api(): FleetApi? {
        val c = _credentials.value ?: return null
        cached?.let { (cc, api) -> if (cc == c) return api else api.close() }
        return factory.create(c.server, c.fingerprint, c.token).also { cached = c to it }
    }

    /** Redeem [text] (a `ptj1.` or `ptj2.` code) and keep the token. Views and admins only. */
    suspend fun join(text: String): Credentials {
        val code = JoinCode.decode(text)
        val api = factory.create(code.url, code.fingerprint, null)
        val resp = try {
            api.join(code)
        } finally {
            api.close()
        }
        if (resp.role != "view" && resp.role != "admin") {
            throw ApiError.Forbidden(
                "This join code is for a ${resp.role}, not a view: create one with `pooltime server add-view NAME`.",
            )
        }
        val c = Credentials(code.url, code.fingerprint, resp.token, resp.name, resp.role)
        store.save(c)
        _credentials.value = c
        return c
    }

    fun leave() {
        cached?.second?.close()
        cached = null
        store.clear()
        _credentials.value = null
    }
}
