package dev.pooltime.core.net

import io.ktor.client.engine.HttpClientEngine

/**
 * An HTTP engine that trusts exactly one certificate: the one whose DER SHA-256 is
 * [fingerprint] (lowercase hex, from the join code). No CA, user or system root is trusted, and
 * the host name is not checked (the pin already names the one certificate; the phone may reach the
 * server by an address the certificate does not list, such as a VPN IP).
 */
expect fun pinnedHttpEngine(fingerprint: String): HttpClientEngine

/** Thrown by the trust check when the presented certificate is not the pinned one. */
class PinMismatchException(val presented: String) : Exception("certificate pin mismatch")
