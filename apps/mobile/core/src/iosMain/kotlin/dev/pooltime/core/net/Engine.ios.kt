package dev.pooltime.core.net

import io.ktor.client.engine.HttpClientEngine
import io.ktor.client.engine.darwin.Darwin
import io.ktor.client.engine.darwin.DarwinHttpRequestException
import kotlinx.cinterop.ExperimentalForeignApi
import kotlinx.cinterop.UByteVar
import kotlinx.cinterop.addressOf
import kotlinx.cinterop.allocArray
import kotlinx.cinterop.get
import kotlinx.cinterop.memScoped
import kotlinx.cinterop.usePinned
import platform.CoreCrypto.CC_SHA256
import platform.CoreCrypto.CC_SHA256_DIGEST_LENGTH
import platform.CoreFoundation.CFDataGetBytePtr
import platform.CoreFoundation.CFDataGetLength
import platform.CoreFoundation.CFRelease
import platform.Foundation.NSURLAuthenticationMethodServerTrust
import platform.Foundation.NSURLCredential
import platform.Foundation.NSURLErrorCancelled
import platform.Foundation.NSURLErrorCannotConnectToHost
import platform.Foundation.NSURLErrorCannotFindHost
import platform.Foundation.NSURLErrorDNSLookupFailed
import platform.Foundation.NSURLErrorDomain
import platform.Foundation.NSURLErrorNotConnectedToInternet
import platform.Foundation.NSURLErrorServerCertificateHasBadDate
import platform.Foundation.NSURLErrorServerCertificateHasUnknownRoot
import platform.Foundation.NSURLErrorServerCertificateNotYetValid
import platform.Foundation.NSURLErrorServerCertificateUntrusted
import platform.Foundation.NSURLErrorSecureConnectionFailed
import platform.Foundation.NSURLSessionAuthChallengeCancelAuthenticationChallenge
import platform.Foundation.NSURLSessionAuthChallengePerformDefaultHandling
import platform.Foundation.NSURLSessionAuthChallengeUseCredential
import platform.Foundation.credentialForTrust
import platform.Foundation.serverTrust
import platform.Security.SecCertificateCopyData
import platform.Security.SecTrustGetCertificateAtIndex

@OptIn(ExperimentalForeignApi::class)
actual fun pinnedHttpEngine(fingerprint: String): HttpClientEngine = Darwin.create {
    val pin = fingerprint.lowercase()
    handleChallenge { _, _, challenge, completionHandler ->
        val space = challenge.protectionSpace
        if (space.authenticationMethod != NSURLAuthenticationMethodServerTrust) {
            completionHandler(NSURLSessionAuthChallengePerformDefaultHandling, null)
            return@handleChallenge
        }
        val trust = space.serverTrust
        val leaf = trust?.let { SecTrustGetCertificateAtIndex(it, 0) }
        val got = leaf?.let { certSha256(it) }
        if (trust != null && got == pin) {
            completionHandler(NSURLSessionAuthChallengeUseCredential, NSURLCredential.credentialForTrust(trust))
        } else {
            completionHandler(NSURLSessionAuthChallengeCancelAuthenticationChallenge, null)
        }
    }
}

/** NSURLSession's default handling: the system trust store and host name verification. */
actual fun systemTrustHttpEngine(): HttpClientEngine = Darwin.create {}

@OptIn(ExperimentalForeignApi::class)
private fun certSha256(cert: platform.Security.SecCertificateRef): String? {
    val data = SecCertificateCopyData(cert) ?: return null
    try {
        val len = CFDataGetLength(data).toInt()
        val ptr = CFDataGetBytePtr(data) ?: return null
        return memScoped {
            val out = allocArray<UByteVar>(CC_SHA256_DIGEST_LENGTH)
            CC_SHA256(ptr, len.toUInt(), out)
            (0 until CC_SHA256_DIGEST_LENGTH).joinToString("") { out[it].toString(16).padStart(2, '0') }
        }
    } finally {
        CFRelease(data)
    }
}

/** The pinned engine cancels a challenge whose certificate is not the pin. */
private val pinCodes = setOf(NSURLErrorCancelled, NSURLErrorSecureConnectionFailed)

/** The system's own trust evaluation failed: only the system-trust engine gets these. */
private val untrustedCodes = setOf(
    NSURLErrorServerCertificateUntrusted,
    NSURLErrorServerCertificateHasUnknownRoot,
    NSURLErrorServerCertificateHasBadDate,
    NSURLErrorServerCertificateNotYetValid,
)

actual fun platformNetworkError(e: Throwable): ApiError? {
    val darwin = e.causes().filterIsInstance<DarwinHttpRequestException>().firstOrNull() ?: return null
    val err = darwin.origin
    if (err.domain == NSURLErrorDomain && err.code in untrustedCodes) return ApiError.CertificateUntrusted(e)
    if (err.domain == NSURLErrorDomain && err.code in pinCodes) return ApiError.CertificateMismatch(e)
    return ApiError.Unreachable(e)
}

private val neverConnectedCodes = setOf(
    NSURLErrorCannotConnectToHost,
    NSURLErrorCannotFindHost,
    NSURLErrorDNSLookupFailed,
    NSURLErrorNotConnectedToInternet,
)

actual fun platformNeverConnected(e: Throwable): Boolean =
    e.causes().filterIsInstance<DarwinHttpRequestException>().any { it.origin.domain == NSURLErrorDomain && it.origin.code in neverConnectedCodes }
