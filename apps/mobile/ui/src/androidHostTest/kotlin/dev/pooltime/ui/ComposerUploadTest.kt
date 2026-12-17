package dev.pooltime.ui

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.width
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.unit.dp
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.upload.UploadPhase
import dev.pooltime.core.upload.UploadUi
import dev.pooltime.core.upload.canUpload
import dev.pooltime.ui.screens.transcript.Composer
import dev.pooltime.ui.screens.transcript.UPLOAD_CHIP
import dev.pooltime.ui.theme.PooltimeTheme
import dev.pooltime.core.repo.ThemeMode
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/** The composer's "+" offers File only when the machine and the server take uploads; the upload's chip. */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h891dp-xxhdpi")
class ComposerUploadTest {
    @get:Rule
    val rule = createComposeRule()

    private var photos = 0
    private var files = 0
    private var cancels = 0
    private var dismissals = 0

    private val machine = MachineInfo(name = "mini-1", capabilities = listOf(Capability.REPLY, Capability.IMAGES, Capability.UPLOADS))
    private val server = Snapshot(serverCapabilities = listOf(Capability.UPLOADS))

    /** The composer as the session screen sets it up for [m] on [snap]. */
    private fun show(m: MachineInfo = machine, snap: Snapshot = server, upload: UploadUi? = null) = rule.setContent {
        PooltimeTheme(ThemeMode.Light) {
            Box(Modifier.width(411.dp)) {
                Composer(
                    value = TextFieldValue(""), onValue = {}, suggestions = emptyList(), onPick = {}, images = emptyList(), onRemoveImage = {},
                    onAttach = if (Capability.IMAGES in m.capabilities) ({ photos++ }) else null,
                    busy = false, enabled = true, hint = "Message", onSend = {},
                    onAttachFile = if (canUpload(m, snap)) ({ files++ }) else null,
                    upload = upload, onCancelUpload = { cancels++ }, onDismissUpload = { dismissals++ },
                )
            }
        }
    }

    @Test
    fun withoutAMachineThatTakesUploadsPlusPicksAPhotoAtOnce() {
        show(m = machine.copy(capabilities = listOf(Capability.REPLY, Capability.IMAGES)))
        rule.onNodeWithContentDescription("Attach a photo").performClick()
        assertEquals(1, photos)
        rule.onNodeWithText("File").assertDoesNotExist()
    }

    @Test
    fun withoutAServerThatTakesUploadsThereIsNoFileOption() {
        show(snap = Snapshot())
        rule.onNodeWithContentDescription("Attach a photo").performClick()
        assertEquals(1, photos)
        rule.onNodeWithText("File").assertDoesNotExist()
    }

    @Test
    fun withBothPlusOffersPhotoAndFile() {
        show()
        rule.onNodeWithContentDescription("Attach").performClick()
        rule.onNodeWithText("Photo").assertIsDisplayed()
        rule.onNodeWithText("File").assertIsDisplayed().performClick()
        assertEquals(1, files)
        assertEquals(0, photos)
    }

    @Test
    fun aMachineWithoutImagesStillTakesFiles() {
        show(m = machine.copy(capabilities = listOf(Capability.REPLY, Capability.UPLOADS)))
        rule.onNodeWithContentDescription("Attach").performClick()
        rule.onNodeWithText("Photo").assertDoesNotExist()
        rule.onNodeWithText("File").performClick()
        assertEquals(1, files)
    }

    @Test
    fun theChipShowsProgressAndCancels() {
        show(upload = UploadUi("clip.mp4", UploadPhase.Uploading, fraction = 0.42f))
        rule.onNodeWithTag(UPLOAD_CHIP).assertIsDisplayed()
        rule.onNodeWithText("clip.mp4").assertIsDisplayed()
        rule.onNodeWithText("Uploading 42%").assertIsDisplayed()
        rule.onNodeWithContentDescription("Cancel upload").performClick()
        assertEquals(1, cancels)
    }

    @Test
    fun aFailedUploadSaysWhyAndIsDismissed() {
        show(upload = UploadUi("clip.mp4", UploadPhase.Failed, error = "The fleet server's upload space is full: try again later."))
        rule.onNodeWithText("The fleet server's upload space is full: try again later.").assertIsDisplayed()
        rule.onNodeWithContentDescription("Dismiss").performClick()
        assertEquals(1, dismissals)
    }
}
