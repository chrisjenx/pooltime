package dev.pooltime.core

import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.PinMismatchException
import dev.pooltime.core.net.platformNetworkError
import java.security.cert.CertPathValidatorException
import java.security.cert.CertificateException
import javax.net.ssl.SSLHandshakeException
import javax.net.ssl.SSLPeerUnverifiedException
import kotlin.test.Test
import kotlin.test.assertIs
import kotlin.test.assertTrue

class EngineErrorTest {
    private fun handshake(cause: Throwable) = SSLHandshakeException("handshake").apply { initCause(cause) }

    @Test
    fun aPinMismatchSaysPin() {
        val e = platformNetworkError(handshake(CertificateException("certificate pin mismatch", PinMismatchException("ff"))))
        assertIs<ApiError.CertificateMismatch>(e)
        assertTrue(e !is ApiError.CertificateUntrusted)
    }

    @Test
    fun systemTrustFailuresSayUntrustedNotUnreachable() {
        assertIs<ApiError.CertificateUntrusted>(platformNetworkError(handshake(CertificateException(CertPathValidatorException("unknown CA")))))
        assertIs<ApiError.CertificateUntrusted>(platformNetworkError(SSLPeerUnverifiedException("Hostname fleet.example.com not verified")))
        // Still a certificate failure: final, like a pin mismatch.
        assertIs<ApiError.CertificateMismatch>(platformNetworkError(handshake(CertPathValidatorException("expired"))))
    }

    @Test
    fun otherTlsFailuresStayUnreachable() {
        assertIs<ApiError.Unreachable>(platformNetworkError(SSLHandshakeException("connection reset")))
    }
}
