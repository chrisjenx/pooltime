package dev.pooltime.ui

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.width
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertTextEquals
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
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.test.click
import androidx.compose.ui.test.performKeyInput
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.performTextInputSelection
import androidx.compose.ui.test.pressKey
import androidx.compose.ui.test.requestFocus
import androidx.compose.ui.text.TextRange
import dev.pooltime.core.drafts.AttachmentState
import dev.pooltime.core.drafts.AttachmentUi
import dev.pooltime.core.upload.UploadPhase
import dev.pooltime.core.upload.canUpload
import dev.pooltime.ui.components.COMPOSER_FIELD
import dev.pooltime.ui.screens.transcript.Composer
import dev.pooltime.ui.screens.transcript.SEND_BLOCKED
import dev.pooltime.ui.theme.PooltimeTheme
import dev.pooltime.core.repo.ThemeMode
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/** The composer's "+" offers File only when the machine and the server take uploads; attachments as tags in the text. */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h891dp-xxhdpi")
class ComposerUploadTest {
    @get:Rule
    val rule = createComposeRule()

    private var photos = 0
    private var files = 0
    private var tapped = mutableListOf<Int>()
    private var text = ""

    private val machine = MachineInfo(name = "mini-1", capabilities = listOf(Capability.REPLY, Capability.IMAGES, Capability.UPLOADS))
    private val server = Snapshot(serverCapabilities = listOf(Capability.UPLOADS))

    /** The composer as the session screen sets it up for [m] on [snap]. */
    private fun show(
        m: MachineInfo = machine,
        snap: Snapshot = server,
        start: String = "",
        attachments: List<AttachmentUi> = emptyList(),
        sendBlocked: String? = null,
    ) = rule.setContent {
        PooltimeTheme(ThemeMode.Light) {
            Box(Modifier.width(411.dp)) {
                var value by remember { mutableStateOf(TextFieldValue(start, TextRange(start.length))) }
                Composer(
                    value = value, onValue = { value = it; text = it.text }, suggestions = emptyList(), onPick = {},
                    onAttach = if (Capability.IMAGES in m.capabilities) ({ photos++ }) else null,
                    busy = false, enabled = true, hint = "Message", onSend = {},
                    onAttachFile = if (canUpload(m, snap)) ({ files++ }) else null,
                    attachments = attachments, onAttachment = { tapped += it }, sendBlocked = sendBlocked,
                )
            }
        }
    }

    private val clip = AttachmentUi(2, "[File #2: clip.mp4]", "clip.mp4", image = false, state = AttachmentState.Uploading, phase = UploadPhase.Uploading, fraction = 0.42f)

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
    fun anUploadIsOneTagInTheTextShowingItsProgressAndSendWaits() {
        show(start = "look [File #2: clip.mp4] ", attachments = listOf(clip), sendBlocked = "Waiting for the upload to finish…")
        // Drawn once, in line, with how far it is; no chip row besides the field.
        rule.onNodeWithTag(COMPOSER_FIELD).assertTextEquals("look [File #2: clip.mp4 · 42%] ")
        rule.onNodeWithText("clip.mp4").assertDoesNotExist()
        rule.onNodeWithTag(SEND_BLOCKED).assertIsDisplayed()
        rule.onNodeWithContentDescription("Send").assertIsNotEnabled()
    }

    @Test
    fun aFailedOrReadyTagReadsAsSuch() {
        show(start = "[File #2: clip.mp4] ", attachments = listOf(clip.copy(state = AttachmentState.Failed, phase = UploadPhase.Failed, error = "full")))
        rule.onNodeWithTag(COMPOSER_FIELD).assertTextEquals("[File #2: clip.mp4 · failed] ")
    }

    @Test
    fun aTapOnATagIsSeenAndTheCursorStaysOutOfIt() {
        show(start = "look [File #2: clip.mp4] ok", attachments = listOf(clip.copy(state = AttachmentState.Ready)))
        val field = rule.onNodeWithTag(COMPOSER_FIELD)
        // The cursor moved into the tag without a finger (a screen reader, say): no tap.
        field.performTextInputSelection(TextRange(10))
        rule.waitForIdle()
        assertEquals(emptyList<Int>(), tapped)
        // Right after a finger let go (at the line's end, clear of the tag), it is one.
        field.performTouchInput { click(centerRight - Offset(4f, 0f)) }
        field.performTextInputSelection(TextRange(10))
        rule.waitForIdle()
        assertEquals(listOf(2), tapped)
    }

    @Test
    fun oneBackspaceTakesTheWholeTag() {
        show(start = "look [File #2: clip.mp4]", attachments = listOf(clip.copy(state = AttachmentState.Ready)))
        val field = rule.onNodeWithTag(COMPOSER_FIELD)
        field.requestFocus()
        field.performTextInputSelection(TextRange("look [File #2: clip.mp4]".length))
        field.performKeyInput { pressKey(Key.Backspace) }
        rule.waitForIdle()
        assertEquals("look ", text)
    }
}
