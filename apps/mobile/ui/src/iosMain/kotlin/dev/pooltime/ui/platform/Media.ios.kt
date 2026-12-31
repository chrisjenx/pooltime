package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable
import androidx.compose.runtime.key
import androidx.compose.runtime.remember
import platform.Foundation.NSURL
import androidx.compose.ui.Modifier
import androidx.compose.ui.viewinterop.UIKitView
import kotlinx.cinterop.BetaInteropApi
import kotlinx.cinterop.ExperimentalForeignApi
import kotlinx.cinterop.addressOf
import kotlinx.cinterop.readValue
import kotlinx.cinterop.useContents
import kotlinx.cinterop.usePinned
import platform.CoreGraphics.CGRectZero
import platform.CoreGraphics.CGSizeMake
import platform.Foundation.NSData
import platform.Foundation.base64EncodedStringWithOptions
import platform.Foundation.create
import platform.PDFKit.PDFDocument
import platform.PDFKit.PDFView
import platform.PhotosUI.PHPickerConfiguration
import platform.PhotosUI.PHPickerFilter
import platform.PhotosUI.PHPickerResult
import platform.PhotosUI.PHPickerViewController
import platform.PhotosUI.PHPickerViewControllerDelegateProtocol
import platform.UIKit.UIApplication
import platform.UIKit.UIGraphicsImageRenderer
import platform.UIKit.UIImage
import platform.UIKit.UIImageJPEGRepresentation
import platform.UIKit.UIViewController
import platform.WebKit.WKNavigationAction
import platform.WebKit.WKNavigationActionPolicy
import platform.WebKit.WKNavigationDelegateProtocol
import platform.WebKit.WKWebView
import platform.WebKit.WKWebViewConfiguration
import platform.WebKit.WKWebsiteDataStore
import platform.darwin.NSObject
import platform.darwin.dispatch_async
import platform.darwin.dispatch_get_main_queue

@OptIn(ExperimentalForeignApi::class, BetaInteropApi::class)
internal fun ByteArray.toNSData(): NSData = if (isEmpty()) NSData() else usePinned { NSData.create(bytes = it.addressOf(0), length = size.toULong()) }

internal fun topController(): UIViewController? {
    var vc = UIApplication.sharedApplication.keyWindow?.rootViewController
    while (vc?.presentedViewController != null) vc = vc.presentedViewController
    return vc
}

@OptIn(ExperimentalForeignApi::class)
private fun downscaleJpeg(image: UIImage): NSData? {
    val (w, h) = image.size.useContents { width to height }
    val scale = minOf(1.0, MAX_IMAGE_EDGE / maxOf(w, h))
    val sized = if (scale < 1.0) {
        UIGraphicsImageRenderer(size = CGSizeMake(w * scale, h * scale)).imageWithActions { _ ->
            image.drawInRect(platform.CoreGraphics.CGRectMake(0.0, 0.0, w * scale, h * scale))
        }
    } else image
    return UIImageJPEGRepresentation(sized, 0.85)
}

private class PickerDelegate(val onPicked: (PickedImage) -> Unit) : NSObject(), PHPickerViewControllerDelegateProtocol {
    override fun picker(picker: PHPickerViewController, didFinishPicking: List<*>) {
        picker.dismissViewControllerAnimated(true, null)
        val result = didFinishPicking.firstOrNull() as? PHPickerResult ?: return
        result.itemProvider.loadDataRepresentationForTypeIdentifier("public.image") { data, _ ->
            val jpeg = data?.let { UIImage(data = it) }?.let(::downscaleJpeg) ?: return@loadDataRepresentationForTypeIdentifier
            val b64 = jpeg.base64EncodedStringWithOptions(0u)
            dispatch_async(dispatch_get_main_queue()) { onPicked(PickedImage("jpg", b64)) }
        }
    }
}

@Composable
actual fun rememberImagePicker(onPicked: (PickedImage) -> Unit): () -> Unit {
    // Kept alive by the composition: the picker holds its delegate weakly.
    val delegate = remember { PickerDelegate(onPicked) }
    return {
        val config = PHPickerConfiguration().apply {
            filter = PHPickerFilter.imagesFilter
            selectionLimit = 1
        }
        val picker = PHPickerViewController(configuration = config)
        picker.delegate = delegate
        topController()?.presentViewController(picker, animated = true, completion = null)
    }
}

/** Not on iOS yet: no File in the composer. */
@Composable
actual fun rememberFilePicker(onPicked: (dev.pooltime.core.upload.UploadSource) -> Unit): (() -> Unit)? = null

@OptIn(ExperimentalForeignApi::class)
@Composable
actual fun PdfView(bytes: ByteArray, modifier: Modifier) {
    UIKitView(
        factory = {
            PDFView(frame = CGRectZero.readValue()).apply {
                autoScales = true
                document = PDFDocument(data = bytes.toNSData())
            }
        },
        modifier = modifier,
    )
}

@OptIn(ExperimentalForeignApi::class)
@Composable
actual fun HtmlView(html: String, modifier: Modifier, path: String, scripts: Boolean, onLink: (String) -> Unit) {
    // A new web view when scripts are switched; it holds its navigation delegate weakly, so the
    // composition keeps the delegate alive.
    key(scripts, html) {
        val onlyFirstLoad = remember { OnlyFirstLoad() }
        onlyFirstLoad.onLink = onLink
        UIKitView(
            factory = {
                val config = WKWebViewConfiguration().apply {
                    defaultWebpagePreferences.allowsContentJavaScript = scripts
                    // Nothing the page stores (cookies, local storage) outlives the view.
                    websiteDataStore = WKWebsiteDataStore.nonPersistentDataStore()
                }
                WKWebView(frame = CGRectZero.readValue(), configuration = config).apply {
                    navigationDelegate = onlyFirstLoad
                    loadHTMLString(sandboxed(html, scripts), baseURL = NSURL.URLWithString(pageBase(path)))
                }
            },
            modifier = modifier,
        )
    }
}

/** Allows the page's own load and cancels every navigation after it, handing a tapped link to the app. */
private class OnlyFirstLoad : NSObject(), WKNavigationDelegateProtocol {
    private var loaded = false
    var onLink: (String) -> Unit = {}

    override fun webView(
        webView: WKWebView,
        decidePolicyForNavigationAction: WKNavigationAction,
        decisionHandler: (WKNavigationActionPolicy) -> Unit,
    ) {
        if (!loaded) {
            loaded = true
            decisionHandler(WKNavigationActionPolicy.WKNavigationActionPolicyAllow)
            return
        }
        decisionHandler(WKNavigationActionPolicy.WKNavigationActionPolicyCancel)
        if (decidePolicyForNavigationAction.navigationType == platform.WebKit.WKNavigationTypeLinkActivated) {
            decidePolicyForNavigationAction.request.URL?.absoluteString?.let { onLink(pageLink(it)) }
        }
    }
}
