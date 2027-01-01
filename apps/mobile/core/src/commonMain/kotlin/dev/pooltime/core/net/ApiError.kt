package dev.pooltime.core.net

import io.ktor.client.network.sockets.ConnectTimeoutException

/** Everything that can go wrong talking to the fleet server, in words a person can act on. */
sealed class ApiError(message: String, cause: Throwable? = null) : Exception(message, cause) {
    /** No TCP/TLS connection: wrong network, VPN down, server stopped, or a timeout. */
    class Unreachable(cause: Throwable? = null) :
        ApiError(
            "Server not reachable: is the phone on the same network or VPN as the fleet server?" +
                (cause?.let { c -> rootMessage(c)?.let { " ($it)" } } ?: ""),
            cause,
        )

    /**
     * The server presented a certificate other than the one the join code pinned. A certificate
     * failure is final (no retry); [CertificateUntrusted] is the system-trust kind.
     */
    open class CertificateMismatch protected constructor(message: String, cause: Throwable?) : ApiError(message, cause) {
        constructor(cause: Throwable? = null) :
            this("The server's certificate does not match this device's pin: join again with a new code.", cause)
    }

    /**
     * System trust (a `ptj2.` join code): the certificate is not trusted by this device's
     * certificate authorities, has expired, or is not for the server's host name.
     */
    class CertificateUntrusted(cause: Throwable? = null) :
        CertificateMismatch(
            "The server's certificate is not trusted by this device or is not for this host name: check the certificate of the proxy in front of the fleet server." +
                (cause?.let { c -> rootMessage(c)?.let { " ($it)" } } ?: ""),
            cause,
        )

    /** 401: the token is unknown or was revoked (`pooltime server revoke`). */
    class Unauthorized(detail: String) :
        ApiError("This device's access was revoked or is invalid ($detail): join again with a new code.")

    /** 403: the token's role does not allow this (a plain view asking for an admin route). */
    class Forbidden(val detail: String) : ApiError(detail)

    /** 426: the server speaks another fleet protocol version. */
    class VersionMismatch(detail: String) : ApiError("The fleet server speaks another protocol version: update pooltime or the app. ($detail)")

    /** Any other non-2xx: the server's own `{ "error": ... }` text, and its `code` when it gave one. */
    class Server(val status: Int, detail: String, val code: String? = null, /** In the server's own words, not those of something before it. */ val own: Boolean = true) : ApiError(detail)

    /** A 2xx whose body this build cannot read. */
    open class Decode protected constructor(message: String, cause: Throwable?) : ApiError(message, cause) {
        constructor(cause: Throwable) : this("Could not read the server's answer: ${cause.message}", cause)
    }

    /** As [Decode], for an answer that must not be repeated anywhere: not even what was wrong with it, which quotes it. */
    class DecodeQuietly : Decode("Could not read the server's answer", null)

    /**
     * The server runs standalone, without a pool (`pooltime server run`). The server's own text says
     * the same thing in other words, so it is kept in [detail] and not repeated in the message (D51).
     */
    class NoPool(val detail: String) :
        ApiError("This fleet server runs without a pool, so chat and pool status are unavailable. Run the server inside `pooltime serve` with [fleet] enabled.")
}

/**
 * The server's 404 for a session whose machine is offline or still reconnecting ("machine X is
 * offline (or still reconnecting): …"): the session comes back with its machine, so this is not
 * an old agent or a removed session.
 */
fun Throwable.machineOffline(): Boolean = this is ApiError.Server && status == 404 && message?.contains(" is offline") == true

/** Maps a platform network exception to [ApiError]; null when it is not a network failure. */
expect fun platformNetworkError(e: Throwable): ApiError?

/** Whether [e] is a platform's failure to connect at all, so nothing was sent. */
expect fun platformNeverConnected(e: Throwable): Boolean

/** Whether nothing of a request that failed with [e] can have reached the server. */
fun neverConnected(e: Throwable): Boolean = e.causes().any { it is ConnectTimeoutException } || platformNeverConnected(e)

/** Walks the cause chain. */
internal fun Throwable.causes(): Sequence<Throwable> = generateSequence(this) { it.cause?.takeIf { c -> c !== it } }

/** The innermost cause's message, short, for showing next to a friendly explanation. */
internal fun rootMessage(e: Throwable): String? {
    val root = e.causes().last()
    val msg = root.message?.takeIf { it.isNotBlank() } ?: return root::class.simpleName
    return msg.lineSequence().first().take(120)
}
