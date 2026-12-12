package dev.pooltime.core.proto

import kotlinx.serialization.Serializable
import kotlin.io.encoding.Base64

/**
 * What a join code carries (`src/fleet/server/auth.rs`): server URL, how to trust it, secret.
 *
 * A pinned code (`ptj1.`) carries the server certificate's SHA-256 [fingerprint]. A system-trust
 * code (`ptj2.`, `trust: "system"`, for a server behind a reverse proxy with a public certificate)
 * has an empty [fingerprint]: the phone then verifies the server with the system trust store and
 * the URL's host name.
 */
@Serializable
data class JoinCode(val url: String, val fingerprint: String = "", val code: String, val trust: String? = null) {
    /** `host:port` of [url], for showing before joining. */
    val hostPort: String
        get() = url.substringAfter("://").trimEnd('/')

    /** True for a system-trust code: no pin, the system's certificate authorities instead. */
    val systemTrust: Boolean
        get() = trust == TRUST_SYSTEM

    /** How to trust the server this code names. */
    val serverTrust: dev.pooltime.core.net.ServerTrust
        get() = if (systemTrust) dev.pooltime.core.net.ServerTrust.System else dev.pooltime.core.net.ServerTrust.Pinned(fingerprint)

    companion object {
        const val PREFIX = "ptj1."
        const val PREFIX_V2 = "ptj2."
        const val TRUST_SYSTEM = "system"

        /** Whether [s] starts like a join code this app reads. */
        fun looksLikeCode(s: String): Boolean = s.startsWith(PREFIX) || s.startsWith(PREFIX_V2)

        /**
         * Decodes `ptj1.<base64url json>` or `ptj2.<base64url json>`; whitespace and line breaks
         * from copying are ignored. A `ptj1.` code always pins (a `trust` in it is refused, never
         * obeyed); a `ptj2.` code must name a trust mode this app knows.
         */
        fun decode(input: String): JoinCode {
            val compact = input.filterNot { it.isWhitespace() }
            val v2 = compact.startsWith(PREFIX_V2)
            val body = when {
                compact.startsWith(PREFIX) -> compact.removePrefix(PREFIX)
                v2 -> compact.removePrefix(PREFIX_V2)
                compact.startsWith("ptj") -> throw JoinCodeException("this join code is from a newer pooltime: update the app")
                else -> throw JoinCodeException("not a pooltime join code (expected `$PREFIX...`)")
            }
            val bytes = try {
                Base64.UrlSafe.withPadding(Base64.PaddingOption.ABSENT_OPTIONAL).decode(body)
            } catch (e: IllegalArgumentException) {
                throw JoinCodeException("join code is not valid base64", e)
            }
            val code = try {
                FleetJson.decodeFromString(serializer(), bytes.decodeToString())
            } catch (e: Exception) {
                throw JoinCodeException("join code content is malformed", e)
            }
            if (!code.url.startsWith("https://")) throw JoinCodeException("join code has no https server URL")
            if (v2) {
                when {
                    code.trust == null -> throw JoinCodeException("join code content is malformed (no trust mode)")
                    code.trust != TRUST_SYSTEM -> throw JoinCodeException("this join code needs a newer pooltime app (trust mode ${code.trust})")
                    code.fingerprint.isNotEmpty() -> throw JoinCodeException("join code content is malformed (system trust with a fingerprint)")
                }
                return code.copy(url = code.url.trimEnd('/'))
            }
            if (code.trust != null) throw JoinCodeException("join code content is malformed (a `$PREFIX` code always pins)")
            val fp = code.fingerprint.lowercase()
            if (fp.length != 64 || fp.any { it !in "0123456789abcdef" }) {
                throw JoinCodeException("join code has no valid certificate fingerprint")
            }
            return code.copy(url = code.url.trimEnd('/'), fingerprint = fp)
        }
    }
}

class JoinCodeException(message: String, cause: Throwable? = null) : Exception(message, cause)
