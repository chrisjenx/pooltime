package dev.pooltime.ui

import android.os.Looper
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Canvas
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.Paint
import androidx.compose.ui.graphics.painter.BitmapPainter
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.doubleClick
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.pinch
import androidx.compose.ui.unit.dp
import androidx.media3.common.MediaItem
import androidx.media3.common.Player
import androidx.media3.common.SimpleBasePlayer
import com.github.takahirom.roborazzi.captureRoboImage
import com.google.common.util.concurrent.Futures
import com.google.common.util.concurrent.ListenableFuture
import dev.pooltime.core.media.TooLarge
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.vm.FileUi
import dev.pooltime.ui.components.ZOOMABLE_IMAGE
import dev.pooltime.ui.components.ZoomableImage
import dev.pooltime.ui.components.fillFactor
import dev.pooltime.ui.platform.MEDIA_PLAYER
import dev.pooltime.ui.platform.PlayerChrome
import dev.pooltime.ui.platform.decodePainter
import dev.pooltime.ui.screens.SCRIPTS_BANNER
import dev.pooltime.ui.screens.ScriptsBanner
import dev.pooltime.ui.screens.ScriptsOn
import dev.pooltime.ui.screens.TooBigFile
import dev.pooltime.ui.theme.PooltimeTheme
import me.saket.telephoto.zoomable.ZoomableState
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/**
 * The file viewer's media: the player's controls (over a stand-in player: no decoding on the JVM),
 * zooming an image, the too-large message and the banner over a page whose scripts are off.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h891dp-xxhdpi")
class FileViewerMediaTest {
    @get:Rule
    val rule = createComposeRule()

    private fun show(content: @Composable () -> Unit) = rule.setContent { PooltimeTheme(ThemeMode.Light) { content() } }

    private fun shot(name: String) = rule.onRoot().captureRoboImage("build/outputs/roborazzi/$name.png")

    /** A paused player 31 s into a 95 s file, as the controls see it. */
    private class StillPlayer : SimpleBasePlayer(Looper.getMainLooper()) {
        var wantsPlay = false
        var level = 1f

        override fun getState(): State = State.Builder()
            .setAvailableCommands(
                Player.Commands.Builder().addAll(
                    Player.COMMAND_PLAY_PAUSE, Player.COMMAND_SEEK_IN_CURRENT_MEDIA_ITEM, Player.COMMAND_SEEK_BACK,
                    Player.COMMAND_SEEK_FORWARD, Player.COMMAND_GET_CURRENT_MEDIA_ITEM, Player.COMMAND_GET_TIMELINE,
                    Player.COMMAND_GET_VOLUME, Player.COMMAND_SET_VOLUME,
                ).build(),
            )
            .setPlaylist(listOf(MediaItemData.Builder("demo").setMediaItem(MediaItem.fromUri("file:///demo.mp4")).setDurationUs(95_000_000).build()))
            .setPlaybackState(Player.STATE_READY)
            .setPlayWhenReady(wantsPlay, Player.PLAY_WHEN_READY_CHANGE_REASON_USER_REQUEST)
            .setContentPositionMs(31_000)
            .setVolume(level)
            .build()

        override fun handleSetPlayWhenReady(playWhenReady: Boolean): ListenableFuture<*> {
            wantsPlay = playWhenReady
            return Futures.immediateVoidFuture()
        }

        override fun handleSetVolume(volume: Float, volumeOperationType: Int): ListenableFuture<*> {
            level = volume
            return Futures.immediateVoidFuture()
        }
    }

    @Test
    fun theVideoPlayerHasPlayScrubMuteAndFullScreen() {
        val player = StillPlayer()
        var full = 0
        show { Box(Modifier.fillMaxSize()) { PlayerChrome(player, video = true, Modifier.fillMaxSize(), fullScreen = false) { full++ } } }
        rule.onNodeWithTag(MEDIA_PLAYER).assertIsDisplayed()
        rule.onNodeWithText("0:31", substring = true, useUnmergedTree = true).assertIsDisplayed()
        rule.onNodeWithText("1:35", substring = true, useUnmergedTree = true).assertIsDisplayed()
        rule.onNodeWithContentDescription("Full screen").performClick()
        assertEquals(1, full)
        shot("media-player-video")
        rule.onNodeWithContentDescription("Play", substring = true, ignoreCase = true).performClick()
        rule.waitForIdle()
        assertTrue(player.wantsPlay)
        player.release()
    }

    @Test
    fun audioShowsANoteAndNoFullScreen() {
        val player = StillPlayer()
        show { Box(Modifier.fillMaxWidth().height(240.dp)) { PlayerChrome(player, video = false, Modifier.fillMaxSize(), fullScreen = false) {} } }
        assertEquals(0, rule.onAllNodes(androidx.compose.ui.test.hasContentDescription("Full screen")).fetchSemanticsNodes().size)
        shot("media-player-audio")
        player.release()
    }

    private fun checkerboard(w: Int, h: Int): ImageBitmap {
        val img = ImageBitmap(w, h)
        val c = Canvas(img)
        val a = Paint().apply { color = Color(0xFF3B82F6) }
        val b = Paint().apply { color = Color(0xFFF59E0B) }
        val cell = 20
        for (y in 0 until h step cell) for (x in 0 until w step cell) {
            c.drawRect(x.toFloat(), y.toFloat(), (x + cell).toFloat(), (y + cell).toFloat(), if ((x / cell + y / cell) % 2 == 0) a else b)
        }
        return img
    }

    @Test
    fun anImageZoomsByDoubleTapAndPinchAndStartsFittedForANewFile() {
        val painter = BitmapPainter(checkerboard(400, 300))
        var key by mutableStateOf("/a/one.png")
        val states = ArrayList<ZoomableState>()
        show { ZoomableImage(painter, "chart", key, Modifier.fillMaxSize(), onState = { if (states.lastOrNull() !== it) states += it }) }
        val first = states.last()
        assertEquals(0f, first.zoomFraction ?: 0f, 0.001f)

        rule.onNodeWithTag(ZOOMABLE_IMAGE).performTouchInput { doubleClick(center) }
        rule.mainClock.advanceTimeBy(2_000)
        rule.waitForIdle()
        assertTrue("double tap zooms in: ${first.zoomFraction} ${first.contentTransformation.scale}", (first.zoomFraction ?: 0f) > 0f)
        shot("image-zoomed")

        // Another file starts fitted, with a zoom of its own.
        key = "/a/two.png"
        rule.waitForIdle()
        val second = states.last()
        assertNotSame(first, second)
        assertEquals(0f, second.zoomFraction ?: 0f, 0.001f)

        rule.onNodeWithTag(ZOOMABLE_IMAGE).performTouchInput {
            pinch(center - Offset(20f, 0f), center - Offset(300f, 0f), center + Offset(20f, 0f), center + Offset(300f, 0f))
        }
        rule.waitForIdle()
        assertTrue("pinching zooms in", (second.zoomFraction ?: 0f) > 0f)
    }

    @Test
    fun aTallScreenshotDoubleTapsToItsWidth() {
        // 1080×6000 in a 1080×2000 space: fitted it is a third as wide; filling, three times that.
        assertEquals(3f, fillFactor(Size(1080f, 6000f), Size(1080f, 2000f)), 0.001f)
        assertEquals(1f, fillFactor(Size(400f, 300f), Size(800f, 600f)), 0.001f)
        assertEquals(1f, fillFactor(Size.Unspecified, Size(800f, 600f)), 0.001f)
    }

    /** Two 1×1 frames, 100 ms each, looping: black then white. */
    private val twoFrameGif = byteArrayOf(
        'G'.code.toByte(), 'I'.code.toByte(), 'F'.code.toByte(), '8'.code.toByte(), '9'.code.toByte(), 'a'.code.toByte(),
        1, 0, 1, 0, 0x80.toByte(), 0, 0,
        0, 0, 0, -1, -1, -1,
        0x21, 0xFF.toByte(), 0x0B, *"NETSCAPE2.0".encodeToByteArray(), 3, 1, 0, 0, 0,
        0x21, 0xF9.toByte(), 4, 0, 10, 0, 0, 0,
        0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 1, 0,
        0x21, 0xF9.toByte(), 4, 0, 10, 0, 0, 0,
        0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x4C, 1, 0,
        0x3B,
    )

    @Test
    fun aGifDecodesToAnAnimatedPainter() {
        val p = decodePainter(twoFrameGif)
        assertEquals(Size(1f, 1f), p.intrinsicSize)
        assertTrue("animated, not a still bitmap: ${p::class.simpleName}", p !is BitmapPainter)
    }

    @Test
    fun aFileOverTheCapSaysHowBigItIs() {
        show { TooBigFile(FileUi.TooBig(TooLarge(31, 25)), "build-box") }
        rule.onNodeWithText("Too large to open on the phone (31 MB, limit 25 MB)").assertIsDisplayed()
        rule.onNodeWithText("Open it on build-box instead.", substring = true).assertIsDisplayed()
        shot("file-too-large")
    }

    @Test
    fun aPageWithScriptsOffOffersToRunThem() {
        var run = 0
        var always = 0
        show { ScriptsBanner("build-box", onRun = { run++ }, onAlways = { always++ }) }
        rule.onNodeWithTag(SCRIPTS_BANNER).assertIsDisplayed()
        rule.onNodeWithText("This page uses scripts — they're off.").assertIsDisplayed()
        shot("scripts-banner")
        rule.onNodeWithText("Run scripts").performClick()
        rule.onNodeWithText("Always for build-box").performClick()
        assertEquals(1, run)
        assertEquals(1, always)
    }

    @Test
    fun aPageRunningScriptsCanSwitchThemOff() {
        var off = 0
        show { ScriptsOn(onOff = { off++ }) }
        rule.onNodeWithText("Scripts on").performClick()
        assertEquals(1, off)
        shot("scripts-on")
    }
}
