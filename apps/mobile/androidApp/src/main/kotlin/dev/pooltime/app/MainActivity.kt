package dev.pooltime.app

import android.content.Intent
import android.net.Uri
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.core.content.IntentCompat
import androidx.lifecycle.lifecycleScope
import dev.pooltime.core.DeepLinks
import dev.pooltime.core.Incoming
import dev.pooltime.core.Shared
import dev.pooltime.core.sharedJpeg
import dev.pooltime.core.sharedText
import dev.pooltime.core.readCapped
import dev.pooltime.ui.PooltimeApp
import dev.pooltime.ui.platform.downscaleJpeg
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlin.io.encoding.Base64

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        // A recreated activity (rotation, folding) must not replay the intent that started it.
        if (savedInstanceState == null) handle(intent)
        setContent { PooltimeApp() }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handle(intent)
    }

    private fun handle(intent: Intent?) {
        intent ?: return
        when (intent.action) {
            Intent.ACTION_SEND, Intent.ACTION_SEND_MULTIPLE -> share(intent)
            else -> (intent.dataString ?: pushLink(intent.extras))?.let { if (!Incoming.handle(it)) DeepLinks.handle(it) }
        }
    }

    /** Text, links and images shared from another app become a new session's or chat's draft. */
    private fun share(intent: Intent) {
        val text = sharedText(intent.getStringExtra(Intent.EXTRA_SUBJECT), intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString())
        val uris = buildList {
            if (intent.action == Intent.ACTION_SEND) {
                IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)?.let(::add)
            } else {
                IntentCompat.getParcelableArrayListExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)?.let(::addAll)
            }
        }.take(MAX_SHARED_IMAGES)
        lifecycleScope.launch {
            val images = withContext(Dispatchers.IO) {
                uris.mapNotNull { uri ->
                    runCatching {
                        if (contentResolver.getType(uri)?.startsWith("image/") != true) return@runCatching null
                        val bytes = contentResolver.openInputStream(uri)?.use { readCapped(MAX_SHARED_IMAGE_BYTES, it::read) }
                            ?: return@runCatching null
                        Base64.encode(downscaleJpeg(bytes))
                    }.getOrNull()
                }.mapIndexed { i, b64 -> sharedJpeg(b64, i + 1) }
            }
            Incoming.share(Shared(text, images))
        }
    }

    private companion object {
        const val MAX_SHARED_IMAGES = 4

        /** A shared image larger than this is skipped (a photo is a few MB; this is not one). */
        const val MAX_SHARED_IMAGE_BYTES = 30 * 1024 * 1024
    }
}

