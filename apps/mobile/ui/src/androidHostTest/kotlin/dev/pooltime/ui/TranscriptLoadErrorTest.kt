package dev.pooltime.ui

import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import dev.pooltime.core.vm.TranscriptUi
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.screens.transcript.TranscriptList
import dev.pooltime.ui.theme.PooltimeTheme
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/** A conversation that can't load says why, with Retry, instead of "Loading the conversation…" for ever. */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h891dp-xxhdpi")
class TranscriptLoadErrorTest {
    @get:Rule
    val rule = createComposeRule()

    @Test
    fun aFailedFirstPageShowsTheReasonAndRetry() {
        var retries = 0
        val ui = TranscriptUi(loaded = false, loadError = "Couldn't load the conversation: machine laptop did not answer in time")
        rule.setContent {
            PooltimeTheme {
                TranscriptList(ui, LinkHandler { }, {}, {}, Modifier.fillMaxSize(), onRetry = { retries++ })
            }
        }
        rule.onNodeWithText("Couldn't load the conversation").assertIsDisplayed()
        rule.onNodeWithText("machine laptop did not answer in time", substring = true).assertIsDisplayed()
        rule.onNodeWithText("Retry").performClick()
        assertEquals(1, retries)
    }

    @Test
    fun aFirstPageOnItsWayStillShowsTheSpinner() {
        rule.setContent {
            PooltimeTheme { TranscriptList(TranscriptUi(loaded = false), LinkHandler { }, {}, {}, Modifier.fillMaxSize()) }
        }
        rule.onNodeWithText("Loading the conversation…").assertIsDisplayed()
    }
}
