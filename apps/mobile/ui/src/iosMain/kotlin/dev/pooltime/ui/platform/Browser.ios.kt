package dev.pooltime.ui.platform

import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier

/** Port tunnels are Android only for now; the screen is never opened on iOS (no Ports row). */
@Composable
actual fun BrowserView(url: String, start: String, reload: Int, clearData: Boolean, onCleared: () -> Unit, onPage: (String) -> Unit, modifier: Modifier) {
    Text("Opening a machine's ports isn't available on this device yet.", modifier)
}
