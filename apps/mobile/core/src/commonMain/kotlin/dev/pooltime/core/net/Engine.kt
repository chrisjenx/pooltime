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

/**
 * The engine for a joined server: pinned to [fingerprint], or system trust when it is empty. Only
 * a system-trust join code yields an empty fingerprint ([dev.pooltime.core.proto.JoinCode.decode]
 * refuses a pinned code without a valid one).
 */
fun fleetHttpEngine(fingerprint: String): HttpClientEngine =
    if (fingerprint.isEmpty()) systemTrustHttpEngine() else pinnedHttpEngine(fingerprint)

/** Thrown by the trust check when the presented certificate is not the pinned one. */
class PinMismatchException(val presented: String) : Exception("certificate pin mismatch")
