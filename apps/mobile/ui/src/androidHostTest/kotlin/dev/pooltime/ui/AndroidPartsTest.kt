package dev.pooltime.ui

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.view.View
import android.view.ViewGroup
import android.webkit.WebView
import androidx.activity.ComponentActivity
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.junit4.StateRestorationTester
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.media3.exoplayer.ExoPlayer
import androidx.test.core.app.ApplicationProvider
import dev.pooltime.core.appDatabase
import dev.pooltime.core.drafts.Draft
import dev.pooltime.core.drafts.DraftImage
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.ui.platform.BrowserView
import dev.pooltime.ui.platform.downscaleJpeg
import dev.pooltime.ui.platform.rememberPlayer
import dev.pooltime.ui.screens.pageToOpen
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import java.io.ByteArrayOutputStream

/** What Android itself does for the app: its database, photos, videos and the in-app browser. */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h891dp-xxhdpi")
class AndroidPartsTest {
    @get:Rule
    val rule = createAndroidComposeRule<ComponentActivity>()

    /** Android reads no row over 2 MB by itself: a few photos in a draft crashed the app at every start of that screen. */
    @Test
    fun aDraftWithManyPhotosIsReadAgain() {
        val driver = appDatabase(ApplicationProvider.getApplicationContext())
        val photos = (1..5).map { DraftImage(it, "jpg", "A".repeat(900_000)) }
        DraftStore(driver, CoroutineScope(Dispatchers.Unconfined)).apply { update("session:a", Draft("look", photos)) }.flush()
        val again = DraftStore(driver, CoroutineScope(Dispatchers.Unconfined)).load("session:a")
        assertEquals("look", again.text)
        assertEquals(photos, again.images)
        driver.close()
    }

    /** A phone held upright saves a photo lying down with a note to turn it; the note was lost and the photo sent lying down. */
    @Test
    fun aPhotoIsSentTheWayUpItWasTaken() {
        fun sent(orientation: Int): Bitmap {
            val lying = Bitmap.createBitmap(80, 40, Bitmap.Config.ARGB_8888)
            Canvas(lying).apply {
                drawColor(Color.BLUE)
                drawRect(0f, 0f, 40f, 40f, Paint().apply { color = Color.RED })
            }
            val jpeg = ByteArrayOutputStream().also { lying.compress(Bitmap.CompressFormat.JPEG, 95, it) }.toByteArray()
            val note = byteArrayOf(-1, 0xE1.toByte(), 0, 34) + "Exif".encodeToByteArray() + byteArrayOf(0, 0) + "MM".encodeToByteArray() +
                byteArrayOf(0, 42, 0, 0, 0, 8, 0, 1, 1, 0x12, 0, 3, 0, 0, 0, 1, 0, orientation.toByte(), 0, 0, 0, 0, 0, 0)
            val out = downscaleJpeg(jpeg.copyOfRange(0, 2) + note + jpeg.copyOfRange(2, jpeg.size))
            return BitmapFactory.decodeByteArray(out, 0, out.size)
        }
        fun Bitmap.red(x: Int, y: Int) = getPixel(x, y).let { Color.red(it) > 150 && Color.blue(it) < 100 }
        sent(1).let { assertEquals(80 to 40, it.width to it.height); assertTrue(it.red(10, 20)) }
        // Turned to the right: its left side is its top.
        sent(6).let { assertEquals(40 to 80, it.width to it.height); assertTrue(it.red(20, 10)); assertTrue(!it.red(20, 70)) }
        sent(8).let { assertEquals(40 to 80, it.width to it.height); assertTrue(it.red(20, 70)) }
        sent(3).let { assertEquals(80 to 40, it.width to it.height); assertTrue(it.red(70, 20)) }
        sent(2).let { assertTrue(it.red(70, 20)) }
    }

    @Test
    fun aVideoGoesOnWhereItWasInATurnedPhone() {
        val restore = StateRestorationTester(rule)
        var player: ExoPlayer? = null
        restore.setContent { player = rememberPlayer("/none.mp4") }
        val before = player!!
        rule.runOnUiThread {
            before.seekTo(42_000)
            before.playWhenReady = true
        }
        restore.emulateSavedInstanceStateRestore()
        assertTrue(player !== before)
        rule.runOnUiThread {
            assertEquals(42_000, player!!.currentPosition)
            assertTrue(player!!.playWhenReady)
        }
    }

    @Test
    fun theBrowserComesBackToThePageItShowed() {
        fun web(v: View): WebView? = v as? WebView ?: (v as? ViewGroup)?.let { g -> (0 until g.childCount).firstNotNullOfOrNull { web(g.getChildAt(it)) } }
        fun web() = web(rule.activity.window.decorView)!!
        val restore = StateRestorationTester(rule)
        val home = "http://127.0.0.1:5173/"
        var url by mutableStateOf(home)
        restore.setContent {
            var at by rememberSaveable(url) { mutableStateOf(url) }
            BrowserView(url, at, 0, false, {}, { at = it }, Modifier.fillMaxSize())
        }
        rule.runOnIdle {
            assertEquals(home, shadowOf(web()).lastLoadedUrl)
            web().webViewClient.doUpdateVisitedHistory(web(), home + "orders/7", false)
        }
        restore.emulateSavedInstanceStateRestore()
        rule.runOnIdle { assertEquals(home + "orders/7", shadowOf(web()).lastLoadedUrl) }
        assertEquals(home + "orders/7", pageToOpen(home, home + "orders/7"))
        assertEquals("http://localhost:5173/orders/7", pageToOpen(home, "http://localhost:5173/orders/7"))
        // Another port's page may have no tunnel any more.
        assertEquals(home, pageToOpen(home, "http://127.0.0.1:8080/orders/7"))
        // Another port opens at its own start.
        url = "http://127.0.0.1:8080/"
        rule.runOnIdle { assertEquals("http://127.0.0.1:8080/", shadowOf(web()).lastLoadedUrl) }
    }
}
