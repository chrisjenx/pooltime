package dev.pooltime.ui

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasScrollAction
import androidx.compose.ui.test.junit4.StateRestorationTester
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeDown
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.transcript.Item
import dev.pooltime.core.transcript.groupTools
import dev.pooltime.core.vm.TranscriptUi
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.screens.transcript.TranscriptList
import dev.pooltime.ui.theme.PooltimeTheme
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/** The message being read stays in place when the screen is made anew: a turned phone, a file opened over it, a killed app. */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h891dp-xxhdpi")
class ReadersPlaceTest {
    @get:Rule
    val rule = createComposeRule()

    private var ui by mutableStateOf(messages(0, 200))

    /** What is loaded once the screen is made anew, when that is something else. */
    private var anew: TranscriptUi? = null
    private var made = 0

    /** Messages [from] until [until], received for the [generation]th time. */
    private fun messages(from: Int, until: Int, generation: Int = 1): TranscriptUi {
        val items = (from until until).map { Item.AssistantText("m$it", "Message $it", false) }
        return TranscriptUi(items = items, rows = groupTools(items), loaded = true, canLoadOlder = from > 0, generation = generation)
    }

    private fun show(): StateRestorationTester = StateRestorationTester(rule).apply {
        setContent {
            val first = remember { made++ == 0 }
            PooltimeTheme(ThemeMode.Light) {
                Box(Modifier.fillMaxSize()) { TranscriptList(anew?.takeUnless { first } ?: ui, LinkHandler { }, {}, {}, Modifier.fillMaxSize()) }
            }
        }
    }

    /** Drag up to older messages and say which one is on screen near the top. */
    private fun readOlder(): String {
        rule.onNodeWithText("Message 199").assertIsDisplayed()
        // Slowly, so that it doesn't fly on.
        repeat(3) { rule.onNode(hasScrollAction()).performTouchInput { swipeDown(durationMillis = 2_000) } }
        rule.waitForIdle()
        return (199 downTo 0).map { "Message $it" }.first { m -> rule.onAllNodes(androidx.compose.ui.test.hasText(m)).fetchSemanticsNodes().isNotEmpty() && runCatching { rule.onNodeWithText(m).assertIsDisplayed() }.isSuccess }
            .also { check(it != "Message 199") }
    }

    @Test
    fun scrolledUpTheReaderStaysThere() {
        // The third copy from the server, as after two lost connections: no news when the screen comes back.
        ui = messages(0, 200, generation = 3)
        val screen = show()
        val read = readOlder()
        screen.emulateSavedInstanceStateRestore()
        rule.onNodeWithText(read).assertIsDisplayed()
    }

    @Test
    fun theRowIsFoundAgainWhenFewerAreLoadedAfterTheAppWasKilled() {
        ui = messages(0, 200, generation = 3)
        val screen = show()
        val read = readOlder()
        anew = messages(50, 200)
        screen.emulateSavedInstanceStateRestore()
        rule.onNodeWithText(read).assertIsDisplayed()
    }

    @Test
    fun whatCameMeanwhileIsAnnounced() {
        val screen = show()
        readOlder()
        anew = messages(0, 203)
        screen.emulateSavedInstanceStateRestore()
        rule.onNodeWithText("3 new", substring = true).assertIsDisplayed()
    }

    @Test
    fun aRowThatIsGoneLeadsToTheNewestMessage() {
        val screen = show()
        readOlder()
        anew = messages(198, 260)
        screen.emulateSavedInstanceStateRestore()
        rule.onNodeWithText("Message 259").assertIsDisplayed()
    }

    @Test
    fun atTheNewestMessageItStaysAtTheNewest() {
        val screen = show()
        ui = messages(0, 210)
        rule.onNodeWithText("Message 209").assertIsDisplayed()
        screen.emulateSavedInstanceStateRestore()
        rule.onNodeWithText("Message 209").assertIsDisplayed()
    }

    @Test
    fun historyThatCameAnewStillLeadsToTheNewestMessage() {
        ui = messages(0, 200, generation = 2)
        show()
        readOlder()
        ui = messages(0, 190, generation = 3)
        rule.onNodeWithText("Message 189").assertIsDisplayed()
    }
}
