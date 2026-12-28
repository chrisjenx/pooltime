package dev.pooltime.core.net

import io.ktor.client.engine.HttpClientEngine
import io.ktor.client.engine.okhttp.OkHttp
import java.net.ConnectException
import java.net.NoRouteToHostException
import java.net.SocketTimeoutException
import java.net.UnknownHostException
import java.security.MessageDigest
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import java.util.concurrent.TimeUnit
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLException
import javax.net.ssl.X509TrustManager

/** Trusts exactly the certificate whose DER SHA-256 is [pin]; clients are never trusted. */
class PinnedTrustManager(private val pin: String) : X509TrustManager {
    override fun checkClientTrusted(chain: Array<out X509Certificate>?, authType: String?) =
        throw CertificateException("client certificates are not accepted")

    override fun checkServerTrusted(chain: Array<out X509Certificate>?, authType: String?) {
        val leaf = chain?.firstOrNull() ?: throw CertificateException("no server certificate")
        val got = sha256Hex(leaf.encoded)
        if (got != pin) throw CertificateException("certificate pin mismatch", PinMismatchException(got))
    }

    override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()
}

internal fun sha256Hex(bytes: ByteArray): String =
    MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }

actual fun pinnedHttpEngine(fingerprint: String): HttpClientEngine = OkHttp.create {
    config {
        val tm = PinnedTrustManager(fingerprint.lowercase())
        val ctx = SSLContext.getInstance("TLS")
        ctx.init(null, arrayOf(tm), null)
        sslSocketFactory(ctx.socketFactory, tm)
        // The pin names the one certificate; the host name may be an address it does not list.
        hostnameVerifier { _, _ -> true }
        // Per-request timeouts come from Ktor's HttpTimeout; the live stream must not hit a default.
        readTimeout(0, TimeUnit.MILLISECONDS)
        retryOnConnectionFailure(true)
    }
}

actual fun systemTrustHttpEngine(): HttpClientEngine = OkHttp.create {
    config {
        // OkHttp's defaults: the system trust store and host name verification.
        readTimeout(0, TimeUnit.MILLISECONDS)
        retryOnConnectionFailure(true)
    }
}

actual fun platformNetworkError(e: Throwable): ApiError? {
    val chain = e.causes().toList()
    if (chain.any { it is PinMismatchException }) return ApiError.CertificateMismatch(e)
    if (chain.any { it is ConnectException || it is UnknownHostException || it is NoRouteToHostException || it is SocketTimeoutException }) {
        return ApiError.Unreachable(e)
    }
    // A certificate the system trust store rejects, or one not for this host name (system trust;
    // a pinned engine's refusals carry PinMismatchException, handled above).
    if (chain.any { it is CertificateException || it is java.security.cert.CertPathValidatorException || it is javax.net.ssl.SSLPeerUnverifiedException }) {
        return ApiError.CertificateUntrusted(e)
    }
    if (chain.any { it is SSLException }) return ApiError.Unreachable(e)
    return null
}

actual fun platformNeverConnected(e: Throwable): Boolean =
    e.causes().any { it is ConnectException || it is UnknownHostException || it is NoRouteToHostException }
