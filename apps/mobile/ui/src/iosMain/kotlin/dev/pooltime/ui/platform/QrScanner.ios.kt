package dev.pooltime.ui.platform

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.FilledTonalIconButton
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.UIKitView
import kotlinx.cinterop.ExperimentalForeignApi
import platform.AVFoundation.AVCaptureDevice
import platform.AVFoundation.AVCaptureDeviceInput
import platform.AVFoundation.AVCaptureMetadataOutput
import platform.AVFoundation.AVCaptureMetadataOutputObjectsDelegateProtocol
import platform.AVFoundation.AVCaptureSession
import platform.AVFoundation.AVCaptureVideoPreviewLayer
import platform.AVFoundation.AVLayerVideoGravityResizeAspectFill
import platform.AVFoundation.AVMediaTypeVideo
import platform.AVFoundation.AVMetadataMachineReadableCodeObject
import platform.AVFoundation.AVMetadataObjectTypeQRCode
import kotlinx.cinterop.readValue
import platform.QuartzCore.CATransaction
import platform.QuartzCore.kCATransactionDisableActions
import platform.UIKit.UIView
import platform.darwin.NSObject
import platform.darwin.dispatch_async
import platform.darwin.dispatch_get_global_queue
import platform.darwin.dispatch_get_main_queue
import platform.Foundation.NSNumber
import platform.darwin.DISPATCH_QUEUE_PRIORITY_DEFAULT

/** The simulator has no camera; a real device does. */
@OptIn(ExperimentalForeignApi::class)
actual val qrScanSupported: Boolean
    get() = AVCaptureDevice.defaultDeviceWithMediaType(AVMediaTypeVideo!!) != null

private class QrDelegate(val onCode: (String) -> Unit) : NSObject(), AVCaptureMetadataOutputObjectsDelegateProtocol {
    private var done = false
    override fun captureOutput(
        output: platform.AVFoundation.AVCaptureOutput,
        didOutputMetadataObjects: List<*>,
        fromConnection: platform.AVFoundation.AVCaptureConnection,
    ) {
        if (done) return
        val code = didOutputMetadataObjects.filterIsInstance<AVMetadataMachineReadableCodeObject>()
            .firstNotNullOfOrNull { it.stringValue } ?: return
        done = true
        onCode(code)
    }
}

@OptIn(ExperimentalForeignApi::class)
private class PreviewView(val layer0: AVCaptureVideoPreviewLayer) : UIView(frame = platform.CoreGraphics.CGRectZero.readValue()) {
    init {
        layer.addSublayer(layer0)
    }

    @OptIn(ExperimentalForeignApi::class)
    override fun layoutSubviews() {
        super.layoutSubviews()
        CATransaction.begin()
        CATransaction.setValue(NSNumber(bool = true), kCATransactionDisableActions)
        layer0.setFrame(bounds)
        CATransaction.commit()
    }
}

@OptIn(ExperimentalForeignApi::class)
@Composable
actual fun QrScanner(onResult: (String) -> Unit, onClose: () -> Unit) {
    val session = remember { AVCaptureSession() }
    val delegate = remember { QrDelegate { code -> dispatch_async(dispatch_get_main_queue()) { onResult(code) } } }
    val ok = remember {
        val device = AVCaptureDevice.defaultDeviceWithMediaType(AVMediaTypeVideo!!)
        val input = device?.let { AVCaptureDeviceInput.deviceInputWithDevice(it, null) }
        if (input != null && session.canAddInput(input)) {
            session.addInput(input)
            val output = AVCaptureMetadataOutput()
            if (session.canAddOutput(output)) {
                session.addOutput(output)
                output.setMetadataObjectsDelegate(delegate, dispatch_get_main_queue())
                output.metadataObjectTypes = listOf(AVMetadataObjectTypeQRCode)
                true
            } else {
                false
            }
        } else {
            false
        }
    }
    DisposableEffect(Unit) {
        if (ok) dispatch_async(dispatch_get_global_queue(DISPATCH_QUEUE_PRIORITY_DEFAULT.toLong(), 0u)) { session.startRunning() }
        onDispose { session.stopRunning() }
    }
    Surface(Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.scrim) {
        Box(Modifier.fillMaxSize()) {
            if (ok) {
                UIKitView(
                    factory = {
                        val preview = AVCaptureVideoPreviewLayer(session = session)
                        preview.videoGravity = AVLayerVideoGravityResizeAspectFill
                        PreviewView(preview)
                    },
                    modifier = Modifier.fillMaxSize(),
                )
            } else {
                Text(
                    "No camera available (or camera access is off in Settings). Paste the code instead.",
                    color = Color.White,
                    modifier = Modifier.align(Alignment.Center).padding(24.dp),
                )
            }
            FilledTonalIconButton(onClick = onClose, modifier = Modifier.align(Alignment.TopEnd).safeDrawingPadding().padding(12.dp)) {
                Icon(Icons.Default.Close, "Close")
            }
        }
    }
}

