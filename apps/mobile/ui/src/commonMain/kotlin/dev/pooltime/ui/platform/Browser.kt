package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier

/**
 * A web page from a machine's port, through the phone's loopback (`docs/fleet.md`, "Port
 * tunnels"): scripts, storage and cookies on, as in a browser. Loads [url], the first time at its page
 * [start]; [onPage] says which page shows. Reloads when [reload]
 * changes. With [clearData], the browser's cookies, storage and cache (another machine's, on the
 * same `127.0.0.1` origins) are cleared first, then [onCleared] is called and the page loads.
 */
@Composable
expect fun BrowserView(url: String, start: String, reload: Int, clearData: Boolean, onCleared: () -> Unit, onPage: (String) -> Unit, modifier: Modifier)
