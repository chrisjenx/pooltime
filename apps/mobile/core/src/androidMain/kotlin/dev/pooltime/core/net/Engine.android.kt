package dev.pooltime.core.net

import io.ktor.client.engine.HttpClientEngine
import io.ktor.client.engine.okhttp.OkHttp
import okhttp3.Interceptor
import okhttp3.RequestBody
import okhttp3.Response
import okio.BufferedSink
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

/**
 * Never sends the body of a request again by itself: OkHttp would when a connection breaks after
 * the server read it, and a message would be delivered twice. It still tries another address or
 * connection as long as nothing was sent.
 */
private object PostOnce : Interceptor {
    override fun intercept(chain: Interceptor.Chain): Response {
        val req = chain.request()
        val body = req.body ?: return chain.proceed(req)
        val once = object : RequestBody() {
            override fun contentType() = body.contentType()
            override fun contentLength() = body.contentLength()
            override fun isDuplex() = body.isDuplex()
            override fun isOneShot() = true
            override fun writeTo(sink: BufferedSink) = body.writeTo(sink)
        }
        return chain.proceed(req.newBuilder().method(req.method, once).build())
    }
}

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
        addInterceptor(PostOnce)
    }
}

actual fun systemTrustHttpEngine(): HttpClientEngine = OkHttp.create {
    config {
        // OkHttp's defaults: the system trust store and host name verification.
        readTimeout(0, TimeUnit.MILLISECONDS)
        retryOnConnectionFailure(true)
        addInterceptor(PostOnce)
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

private fun failedToConnect(e: Throwable) = e is ConnectException || e is UnknownHostException || e is NoRouteToHostException

/** Not when an earlier try, which OkHttp adds as suppressed, failed in another way: that one may have got through. */
actual fun platformNeverConnected(e: Throwable): Boolean {
    val chain = e.causes().toList()
    return chain.any(::failedToConnect) && chain.flatMap { it.suppressed.toList() }.all { s -> s.causes().any(::failedToConnect) }
}
