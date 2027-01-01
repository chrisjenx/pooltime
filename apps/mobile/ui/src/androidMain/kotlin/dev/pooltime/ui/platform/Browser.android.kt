package dev.pooltime.ui.platform

import android.annotation.SuppressLint
import android.webkit.CookieManager
import android.webkit.WebStorage
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.viewinterop.AndroidView

@SuppressLint("SetJavaScriptEnabled")
@Composable
actual fun BrowserView(url: String, start: String, reload: Int, clearData: Boolean, onCleared: () -> Unit, onPage: (String) -> Unit, modifier: Modifier) {
    var view by remember { mutableStateOf<WebView?>(null) }
    // Nothing loads until another machine's data is gone.
    var clean by remember { mutableStateOf(!clearData) }
    val cleared by rememberUpdatedState(onCleared)
    val page by rememberUpdatedState(onPage)
    var loaded by remember { mutableStateOf<String?>(null) }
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
                webViewClient = object : WebViewClient() {
                    override fun doUpdateVisitedHistory(view: WebView, url: String, isReload: Boolean) = page(url)
                }
                view = this
            }
        },
        modifier = modifier,
    )
    LaunchedEffect(view) {
        val v = view ?: return@LaunchedEffect
        if (clean) return@LaunchedEffect
        v.clearCache(true)
        v.clearHistory()
        WebStorage.getInstance().deleteAllData()
        val cookies = CookieManager.getInstance()
        cookies.removeAllCookies {
            cookies.flush()
            clean = true
            cleared()
        }
    }
    LaunchedEffect(view, url, clean) {
        val v = view
        if (!clean || v == null || loaded == url) return@LaunchedEffect
        v.loadUrl(if (loaded == null) start else url)
        loaded = url
    }
    LaunchedEffect(view, reload) { if (reload > 0 && clean) view?.reload() }
    DisposableEffect(Unit) {
        onDispose {
            view?.destroy()
            view = null
        }
    }
}
