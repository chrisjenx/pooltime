package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.viewinterop.UIKitViewController
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import kotlinx.cinterop.ExperimentalForeignApi
import kotlinx.coroutines.delay
import platform.AVFAudio.AVAudioSession
import platform.AVFAudio.AVAudioSessionCategoryPlayback
import platform.AVFAudio.setActive
import platform.AVFoundation.AVPlayer
import platform.AVFoundation.AVPlayerItemStatusFailed
import platform.AVFoundation.AVPlayerItemStatusReadyToPlay
import platform.AVFoundation.currentItem
import platform.AVFoundation.pause
import platform.AVFoundation.replaceCurrentItemWithPlayerItem
import platform.AVKit.AVPlayerViewController
import platform.Foundation.NSURL

/**
 * AVKit's player view controller: the system's controls (play and pause, scrubber, volume and
 * mute, full screen, picture in picture). Plays with the ring switch on silent, as video apps do.
 */
@OptIn(ExperimentalForeignApi::class)
@Composable
actual fun MediaPlayer(path: String, video: Boolean, modifier: Modifier, onError: (String) -> Unit) {
    val error by rememberUpdatedState(onError)
    val player = remember(path) { AVPlayer(uRL = NSURL.fileURLWithPath(path)) }
    DisposableEffect(player) {
        runCatching {
            AVAudioSession.sharedInstance().setCategory(AVAudioSessionCategoryPlayback, null)
            AVAudioSession.sharedInstance().setActive(true, null)
        }
        onDispose {
            player.pause()
            player.replaceCurrentItemWithPlayerItem(null)
        }
    }
    // A file AVFoundation can't read (a WebM, an Ogg) fails while loading: then the viewer offers
    // other apps. AVPlayerItem's status is key-value observed in UIKit; a short poll is enough here.
    LaunchedEffect(player) {
        repeat(40) {
            val item = player.currentItem ?: return@LaunchedEffect
            when (item.status) {
                AVPlayerItemStatusFailed -> {
                    error(item.error?.localizedDescription ?: "can't play this file")
                    return@LaunchedEffect
                }
                AVPlayerItemStatusReadyToPlay -> return@LaunchedEffect
            }
            delay(250)
        }
    }
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    DisposableEffect(lifecycle, player) {
        val observer = LifecycleEventObserver { _, e -> if (e == Lifecycle.Event.ON_PAUSE) player.pause() }
        lifecycle.addObserver(observer)
        onDispose { lifecycle.removeObserver(observer) }
    }
    UIKitViewController(
        factory = {
            AVPlayerViewController().apply {
                this.player = player
                showsPlaybackControls = true
            }
        },
        modifier = modifier.testTag(MEDIA_PLAYER),
    )
}
