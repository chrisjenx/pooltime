package dev.pooltime.core.proto

import kotlinx.serialization.Serializable
import kotlin.io.encoding.Base64

/** What a join code carries (`src/fleet/server/auth.rs`): server URL, cert fingerprint, secret. */
@Serializable
data class JoinCode(val url: String, val fingerprint: String, val code: String) {
    /** `host:port` of [url], for showing before joining. */
    val hostPort: String
        get() = url.substringAfter("://").trimEnd('/')

    companion object {
        const val PREFIX = "ptj1."

        /** Decodes `ptj1.<base64url json>`; whitespace and line breaks from copying are ignored. */
        fun decode(input: String): JoinCode {
            val compact = input.filterNot { it.isWhitespace() }
            val body = compact.removePrefix(PREFIX)
            if (body == compact) throw JoinCodeException("not a pooltime join code (expected `$PREFIX...`)")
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
            val fp = code.fingerprint.lowercase()
            if (fp.length != 64 || fp.any { it !in "0123456789abcdef" }) {
                throw JoinCodeException("join code has no valid certificate fingerprint")
            }
            return code.copy(url = code.url.trimEnd('/'), fingerprint = fp)
        }
    }
}

class JoinCodeException(message: String, cause: Throwable? = null) : Exception(message, cause)
