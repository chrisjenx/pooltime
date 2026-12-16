package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier

/**
 * A web page from a machine's port, through the phone's loopback (`docs/fleet.md`, "Tunnels"):
 * scripts, storage and cookies on, as in a browser. Loads [url]; reloads when [reload] changes.
 */
@Composable
expect fun BrowserView(url: String, reload: Int, modifier: Modifier)
