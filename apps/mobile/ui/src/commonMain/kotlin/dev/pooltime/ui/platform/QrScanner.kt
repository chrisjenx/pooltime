package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable

/** Whether this device can scan a QR code (a camera and the platform scanner). */
expect val qrScanSupported: Boolean

/** Full-screen camera that reports the first QR code it reads. */
@Composable
expect fun QrScanner(onResult: (String) -> Unit, onClose: () -> Unit)
