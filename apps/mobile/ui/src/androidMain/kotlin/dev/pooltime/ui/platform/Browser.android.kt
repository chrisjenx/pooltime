package dev.pooltime.ui.platform

import android.annotation.SuppressLint
import android.webkit.CookieManager
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.viewinterop.AndroidView

@SuppressLint("SetJavaScriptEnabled")
@Composable
actual fun BrowserView(url: String, reload: Int, modifier: Modifier) {
    var view by remember { mutableStateOf<WebView?>(null) }
    AndroidView(
        factory = { ctx ->
            WebView(ctx).apply {
                settings.javaScriptEnabled = true
                settings.domStorageEnabled = true
                settings.allowFileAccess = false
                settings.allowContentAccess = false
                settings.builtInZoomControls = true
                settings.displayZoomControls = false
                CookieManager.getInstance().setAcceptCookie(true)
                // Links and redirects stay in this view (a dev server's own pages).
                webViewClient = WebViewClient()
                view = this
            }
        },
        modifier = modifier,
    )
    LaunchedEffect(view, url) { view?.loadUrl(url) }
    LaunchedEffect(view, reload) { if (reload > 0) view?.reload() }
    DisposableEffect(Unit) {
        onDispose {
            view?.destroy()
            view = null
        }
    }
}
