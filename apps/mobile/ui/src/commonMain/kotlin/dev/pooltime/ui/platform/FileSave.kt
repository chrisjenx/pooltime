package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable

/** What to save: a loaded file's bytes, or a file already on the device. */
sealed interface SaveSource {
    class Bytes(val bytes: ByteArray) : SaveSource

    class OnDevice(val path: String) : SaveSource
}

/** How saving went, to tell the user: [message], and [open] to look at the saved file. */
class Saved(val message: String, val open: (() -> Unit)? = null)

/** The words on the button: where a saved file goes on this platform. */
expect val SAVE_LABEL: String

/**
 * Saves a file where the user finds it: the phone's Downloads on Android, a folder they pick in
 * Files on iOS (which says so itself: [onSaved] isn't called).
 */
@Composable
expect fun rememberFileSave(onSaved: (Saved) -> Unit): (name: String, mime: String, source: SaveSource) -> Unit
