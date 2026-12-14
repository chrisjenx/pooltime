package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier

/**
 * Plays the video or audio file at [path] (an app-private copy) with the platform's standard
 * controls: play and pause, a scrubber, mute, and full screen for a video. Nothing starts by
 * itself. [onError] gets the player's reason when it cannot play the file.
 */
@Composable
expect fun MediaPlayer(path: String, video: Boolean, modifier: Modifier, onError: (String) -> Unit)

/** The player in the file viewer. */
const val MEDIA_PLAYER = "media-player"
