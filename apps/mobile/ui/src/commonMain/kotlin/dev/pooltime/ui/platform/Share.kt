package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable

/** Opens the system share sheet with some text. */
@Composable
expect fun rememberShare(): (String) -> Unit

/**
 * Hands a file (a copy of one from a session's machine) to another app: [open] picks an app to open
 * it with (a design file in its design app, say), otherwise the share sheet. The copy is a temporary
 * file only the chosen app may read.
 */
@Composable
expect fun rememberFileHandoff(): (name: String, bytes: ByteArray, mime: String, open: Boolean) -> Unit
