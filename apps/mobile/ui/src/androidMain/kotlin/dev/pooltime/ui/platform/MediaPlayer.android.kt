package dev.pooltime.ui.platform

import android.net.Uri
import androidx.annotation.OptIn
import androidx.activity.compose.LocalActivity
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import dev.pooltime.ui.components.MediaIcons
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.util.UnstableApi
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.ui.compose.material3.PlayerDefaults
import androidx.media3.ui.compose.material3.buttons.MuteButton
import kotlinx.coroutines.delay
import java.io.File
import androidx.media3.ui.compose.material3.Player as PlayerView

/** Media3's ExoPlayer, with Media3's Material 3 controls; a video goes full screen in a dialog. */
@Composable
actual fun MediaPlayer(path: String, video: Boolean, modifier: Modifier, onError: (String) -> Unit) {
    val activity = LocalActivity.current
    val error by rememberUpdatedState(onError)
    val player = rememberPlayer(path)
    DisposableEffect(player) {
        val listener = object : Player.Listener {
            override fun onPlayerError(e: PlaybackException) {
                error(e.message ?: e.errorCodeName)
            }
        }
        player.addListener(listener)
        onDispose {
            player.removeListener(listener)
            player.release()
        }
    }
    // Paused when the app goes to the background; a turned phone plays on.
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    DisposableEffect(lifecycle, player) {
        val observer = LifecycleEventObserver { _, e -> if (e == Lifecycle.Event.ON_PAUSE && activity?.isChangingConfigurations != true) player.pause() }
        lifecycle.addObserver(observer)
        onDispose { lifecycle.removeObserver(observer) }
    }
    var full by rememberSaveable(path) { mutableStateOf(false) }
    if (full) {
        Dialog(
            onDismissRequest = { full = false },
            properties = DialogProperties(usePlatformDefaultWidth = false, decorFitsSystemWindows = false),
        ) {
            PlayerChrome(player, video, Modifier.fillMaxSize().background(Color.Black), fullScreen = true) { full = false }
        }
    } else {
        // One surface at a time: the dialog's while it is open.
        PlayerChrome(player, video, modifier, fullScreen = false) { full = true }
    }
}

/** The player of a file; after a turned phone it goes on where it was. */
@Composable
internal fun rememberPlayer(path: String): ExoPlayer {
    val context = LocalContext.current
    fun open(at: Long, plays: Boolean) = ExoPlayer.Builder(context).build().apply {
        setMediaItem(MediaItem.fromUri(Uri.fromFile(File(path))), at)
        playWhenReady = plays
        prepare()
    }
    return rememberSaveable(path, saver = listSaver<ExoPlayer, Any>({ listOf(it.currentPosition, it.playWhenReady) }, { (at, plays) -> open(at as Long, plays as Boolean) })) { open(0, false) }
}

/**
 * The picture and the controls: tap to show or hide them (they hide by themselves while playing);
 * play/pause and skips back and forward in the middle, the time and a scrubber below, mute and full
 * screen (a video) above, a note for audio.
 */
@OptIn(UnstableApi::class)
@Composable
internal fun PlayerChrome(player: Player, video: Boolean, modifier: Modifier, fullScreen: Boolean, onFullScreen: () -> Unit) {
    var controls by remember { mutableStateOf(true) }
    var playing by remember(player) { mutableStateOf(player.isPlaying) }
    DisposableEffect(player) {
        val l = object : Player.Listener {
            override fun onIsPlayingChanged(isPlaying: Boolean) {
                playing = isPlaying
                if (!isPlaying) controls = true
            }
        }
        player.addListener(l)
        onDispose { player.removeListener(l) }
    }
    // Out of the way while a video plays; audio keeps its controls.
    LaunchedEffect(controls, playing) {
        if (video && controls && playing) {
            delay(3_000)
            controls = false
        }
    }
    Box(
        modifier
            .background(Color.Black)
            .testTag(MEDIA_PLAYER)
            .clickable(interactionSource = remember { MutableInteractionSource() }, indication = null) { controls = !controls },
    ) {
        // Light controls over the picture whatever the app's theme, in the app's accent.
        val accent = MaterialTheme.colorScheme.primary
        MaterialTheme(colorScheme = darkColorScheme(primary = accent)) {
        CompositionLocalProvider(LocalContentColor provides Color.White) {
        PlayerView(
            player = player,
            modifier = Modifier.fillMaxSize(),
            shutter = { Box(Modifier.fillMaxSize().background(Color.Black)) },
            showControls = controls,
            topControls = { p, visible ->
                PlayerDefaults.TopControls(p, visible, Modifier.fillMaxWidth()) {
                    if (!video) Icon(MediaIcons.MusicNote, null, Modifier.align(Alignment.TopStart).padding(16.dp).size(24.dp))
                    Row(Modifier.align(Alignment.TopEnd).padding(4.dp)) {
                        val colors = IconButtonDefaults.iconButtonColors(contentColor = Color.White)
                        MuteButton(it)
                        if (video) {
                            IconButton(onClick = onFullScreen, colors = colors) {
                                if (fullScreen) Icon(MediaIcons.FullscreenExit, "Exit full screen") else Icon(MediaIcons.Fullscreen, "Full screen")
                            }
                        }
                    }
                }
            },
            // One file: no previous or next.
            centerControls = { p, visible ->
                PlayerDefaults.CenterControls(p, visible, Modifier.fillMaxWidth(), backSecondary = {}, forwardSecondary = {})
            },
        )
        }
        }
    }
}
