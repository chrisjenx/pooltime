package dev.pooltime.core.net

import io.ktor.client.engine.HttpClientEngine

/**
 * An HTTP engine that trusts exactly one certificate: the one whose DER SHA-256 is
 * [fingerprint] (lowercase hex, from the join code). No CA, user or system root is trusted, and
 * the host name is not checked (the pin already names the one certificate; the phone may reach the
 * server by an address the certificate does not list, such as a VPN IP).
 */
expect fun pinnedHttpEngine(fingerprint: String): HttpClientEngine

/**
 * An HTTP engine that verifies the server with the platform's system trust store and checks the
 * host name, as any HTTPS client does: for a fleet server behind a reverse proxy with a public
 * certificate (a `ptj2.` system-trust join code).
 */
expect fun systemTrustHttpEngine(): HttpClientEngine

/** How the app trusts a fleet server: one pinned certificate, or the system trust store. */
sealed interface ServerTrust {
    /** Exactly the certificate whose DER SHA-256 is [fingerprint] (64 lowercase hex). */
    data class Pinned(val fingerprint: String) : ServerTrust

    /** The system trust store and the URL's host name. */
    data object System : ServerTrust

    companion object {
        const val SYSTEM = "system"
    }
}

/**
 * The engine for a server. System trust only when asked for explicitly: a pinned trust without a
 * valid fingerprint is refused, never treated as "no pin".
 */
fun fleetHttpEngine(trust: ServerTrust): HttpClientEngine = when (trust) {
    ServerTrust.System -> systemTrustHttpEngine()
    is ServerTrust.Pinned -> {
        val fp = trust.fingerprint.lowercase()
        require(fp.length == 64 && fp.all { it in "0123456789abcdef" }) { "no valid certificate pin for this server: join again" }
        pinnedHttpEngine(fp)
    }
}

/** Thrown by the trust check when the presented certificate is not the pinned one. */
class PinMismatchException(val presented: String) : Exception("certificate pin mismatch")
