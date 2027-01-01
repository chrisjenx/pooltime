package dev.pooltime.ui

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.width
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.assertTextEquals
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.unit.dp
import com.github.takahirom.roborazzi.captureRoboImage
import dev.pooltime.core.model.ModelControl
import dev.pooltime.core.model.ModelLabel
import dev.pooltime.core.model.readout
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.ModelInfo
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.ui.screens.transcript.Composer
import dev.pooltime.ui.screens.transcript.MODEL_BUTTON
import dev.pooltime.ui.screens.transcript.MODEL_SHEET_ERROR
import dev.pooltime.ui.screens.transcript.MODEL_SHEET_PENDING
import dev.pooltime.ui.screens.transcript.MODEL_SWITCH
import dev.pooltime.ui.screens.transcript.ModelButton
import dev.pooltime.ui.screens.transcript.ModelSheetContent
import dev.pooltime.ui.theme.PooltimeTheme
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/**
 * The model and effort control: the composer's button (idle, pending, failed) and the sheet, in both
 * themes. Fake data only. Run with `-Proborazzi.test.record=true` to write the screenshots to
 * `ui/build/outputs/roborazzi/model/`.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h891dp-xxhdpi")
class ModelControlTest {
    @get:Rule
    val rule = createComposeRule()

    private val info = ModelInfo(model = "claude-opus-5-5", effort = "high", modelFlag = "opus", effortFlag = "high")
    private val row = FleetSession(machine = "mini-a", sessionId = "s1", name = "fix login", state = SessionState.Done, modelInfo = info)
    private val now = readout(row, info)
    private val idle = ModelControl.Idle(now, enabled = true)
    private val pending = ModelControl.Pending(now, enabled = false, to = ModelLabel("Sonnet 5.5", "low"), model = "sonnet", effort = "low", sending = true)
    private val failed = ModelControl.Failed(now, enabled = true, to = ModelLabel("Sonnet 5.5", "high"), model = "sonnet", effort = null, error = "mini-a: claude respawn failed")

    private fun shot(name: String) = rule.onRoot().captureRoboImage("build/outputs/roborazzi/model/$name.png")

    private fun show(theme: ThemeMode = ThemeMode.Light, content: @Composable () -> Unit) = rule.setContent { PooltimeTheme(theme) { content() } }

    /** The real composer with the button in its action row. */
    private fun composer(c: ModelControl.Shown, theme: ThemeMode = ThemeMode.Light, onClick: () -> Unit = {}) = show(theme) {
        Composer(
            value = TextFieldValue(""), onValue = {}, suggestions = emptyList(), onPick = {}, onAttach = {},
            busy = false, enabled = true, hint = "Message, / for commands, @ for files", onSend = {},
            extra = { ModelButton(c, onClick) },
        )
    }

    private class Sent {
        val calls = ArrayList<Pair<String?, String?>>()
    }

    private fun sheet(c: ModelControl.Shown, theme: ThemeMode = ThemeMode.Light, sent: Sent = Sent()) = show(theme) {
        Surface(color = MaterialTheme.colorScheme.surfaceContainerLow, modifier = Modifier.width(411.dp)) {
            Column { ModelSheetContent(c) { m, e -> sent.calls += m to e } }
        }
    }

    private fun description(tag: String): String =
        rule.onNodeWithTag(tag).fetchSemanticsNode().config[SemanticsProperties.ContentDescription].single()

    @Test
    fun idleButtonNamesModelAndEffortAndOpensTheSheet() {
        var taps = 0
        composer(idle) { taps++ }
        val button = rule.onNodeWithTag(MODEL_BUTTON)
        assertEquals("Model Opus 5.5, effort high. Change", description(MODEL_BUTTON))
        button.assert(SemanticsMatcher.expectValue(SemanticsProperties.LiveRegion, LiveRegionMode.Polite))
        // The touch target, not the drawn button: 48 dp at least.
        val touch = button.fetchSemanticsNode().touchBoundsInRoot
        val minPx = with(rule.density) { 48.dp.toPx() }
        assertTrue("48 dp target: ${touch.height} px", touch.height >= minPx - 0.5f)
        button.performClick()
        assertEquals(1, taps)
        shot("button-idle")
    }

    @Test
    fun idleButtonDark() {
        composer(idle, ThemeMode.Dark)
        shot("button-idle-dark")
    }

    @Test
    fun pendingButtonShowsTheNewChoiceAndIsOff() {
        composer(pending)
        assertEquals("Switching to Sonnet 5.5 · low", description(MODEL_BUTTON))
        rule.onNodeWithTag(MODEL_BUTTON).assertIsNotEnabled()
        shot("button-pending")
    }

    @Test
    fun pendingButtonDark() {
        composer(pending, ThemeMode.Dark)
        shot("button-pending-dark")
    }

    @Test
    fun failedButtonShowsWhatItStillRunsOn() {
        composer(failed)
        assertEquals("Model change failed. Still Opus 5.5", description(MODEL_BUTTON))
        rule.onNodeWithTag(MODEL_BUTTON).assertIsEnabled()
        shot("button-failed")
    }

    @Test
    fun failedButtonDark() {
        composer(failed, ThemeMode.Dark)
        shot("button-failed-dark")
    }

    @Test
    fun offlineMachineTurnsTheButtonOff() {
        composer(idle.copy(enabled = false))
        rule.onNodeWithTag(MODEL_BUTTON).assertIsNotEnabled()
    }

    @Test
    fun sheetSwitchesOnlyWhatChanged() {
        val sent = Sent()
        sheet(idle, sent = sent)
        rule.onNodeWithText("in use").assertExists()
        rule.onNodeWithText("Restarts the session now. The next request rereads the conversation without its cache.").assertExists()
        rule.onNodeWithTag("model-option-opus").assertIsSelected()
        rule.onNodeWithTag("effort-option-high").assertIsSelected()
        shot("sheet")
        // Nothing changed yet.
        rule.onNodeWithTag(MODEL_SWITCH).assertIsNotEnabled()
        rule.onNodeWithTag("model-option-sonnet").performClick()
        rule.onNodeWithTag(MODEL_SWITCH).assertIsEnabled().performClick()
        rule.onNodeWithTag("effort-option-low").performClick()
        rule.onNodeWithTag(MODEL_SWITCH).performClick()
        assertEquals(listOf<Pair<String?, String?>>("sonnet" to null, "sonnet" to "low"), sent.calls)
    }

    /** The turn that ended while they chose put everything back. */
    @Test
    fun whatIsPickedStaysWhenTheTurnEnds() {
        val working = ModelControl.Idle(readout(row.copy(state = SessionState.Working), info), enabled = true)
        var c: ModelControl.Shown by mutableStateOf(working)
        val sent = Sent()
        show { Column { ModelSheetContent(c) { m, e -> sent.calls += m to e } } }
        rule.onNodeWithTag("model-option-sonnet").performClick()
        rule.onNodeWithTag("effort-option-low").performClick()
        assertTrue(working != idle)
        rule.runOnIdle { c = idle }
        rule.onNodeWithTag(MODEL_SWITCH).assertIsEnabled().performClick()
        assertEquals(listOf<Pair<String?, String?>>("sonnet" to "low"), sent.calls)
    }

    @Test
    fun sheetDark() {
        sheet(idle, ThemeMode.Dark)
        shot("sheet-dark")
    }

    @Test
    fun sheetWhilePendingShowsTheChangeGoing() {
        sheet(pending.copy(now = readout(row.copy(state = SessionState.Working), info)))
        rule.onNodeWithTag(MODEL_SHEET_PENDING).assertExists()
        rule.onNodeWithText("Switching to Sonnet 5.5 · low…").assertExists()
        rule.onNodeWithText("Applies when this turn ends.").assertExists()
        rule.onNodeWithTag(MODEL_SWITCH).assertIsNotEnabled()
        shot("sheet-pending")
    }

    @Test
    fun sheetAfterAFailureSaysWhyAndTriesAgain() {
        val sent = Sent()
        sheet(failed, sent = sent)
        rule.onNodeWithTag(MODEL_SHEET_ERROR).assertTextEquals("Couldn't switch: mini-a: claude respawn failed")
        rule.onNodeWithText("Try again").assertExists()
        rule.onNodeWithTag("model-option-sonnet").assertIsSelected()
        shot("sheet-failed")
        rule.onNodeWithTag(MODEL_SWITCH).assertIsEnabled().performClick()
        assertEquals(listOf<Pair<String?, String?>>("sonnet" to null), sent.calls)
    }

    @Test
    fun sheetFailedDark() {
        sheet(failed, ThemeMode.Dark)
        shot("sheet-failed-dark")
    }

    @Test
    fun effortFixedByTheEnvironmentIsOff() {
        val fixed = info.copy(effortFlag = null, effort = "max", effortFixedBy = "CLAUDE_CODE_EFFORT_LEVEL")
        sheet(ModelControl.Idle(readout(row.copy(state = SessionState.Stopped, modelInfo = fixed), fixed), enabled = true))
        rule.onNodeWithText("Effort is fixed by CLAUDE_CODE_EFFORT_LEVEL on mini-a.").assertExists()
        rule.onNodeWithTag("effort-option-low").assertIsNotEnabled()
        rule.onNodeWithText("Applies with your next message.").assertExists()
    }

    @Test
    fun effortFromTheProfileSaysSo() {
        val fromProfile = info.copy(effortFlag = null, effort = "medium")
        sheet(ModelControl.Idle(readout(row.copy(modelInfo = fromProfile), fromProfile), enabled = true))
        rule.onNodeWithText("Now: medium (profile default)").assertExists()
        rule.onNodeWithTag("effort-option-medium").assertIsSelected()
    }
}
