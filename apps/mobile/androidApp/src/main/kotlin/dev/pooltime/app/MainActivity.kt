package dev.pooltime.app

import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import dev.pooltime.core.DeepLinks
import dev.pooltime.ui.PooltimeApp

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        (intent?.dataString ?: pushLink(intent?.extras))?.let(DeepLinks::handle)
        setContent { PooltimeApp() }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        (intent.dataString ?: pushLink(intent.extras))?.let(DeepLinks::handle)
    }
}
