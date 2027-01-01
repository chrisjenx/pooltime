package dev.pooltime.ui

import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.material3.adaptive.ExperimentalMaterial3AdaptiveApi
import androidx.compose.material3.adaptive.ExperimentalMaterial3AdaptiveComponentOverrideApi
import androidx.compose.material3.adaptive.layout.LocalThreePaneScaffoldOverride
import androidx.compose.material3.adaptive.layout.ThreePaneScaffoldOverride
import androidx.compose.material3.adaptive.layout.ThreePaneScaffoldOverrideScope
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertIsNotFocused
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextInput
import dev.pooltime.core.DeepLinks
import dev.pooltime.core.proto.Block
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.proto.TranscriptEntry
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.koin.compose.KoinIsolatedContext
import org.koin.core.KoinApplication
import org.koin.dsl.koinApplication
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/** Coming back to a screen of the whole app, over a [FakeServer]: what was open and typed is as it was left. */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h914dp-xxhdpi")
class ComesBackTest {
    @get:Rule
    val rule = createAndroidComposeRule<ComponentActivity>()

    private val server = FakeServer(
        Snapshot(
            machines = listOf(MachineInfo(name = "mini-1", online = true, capabilities = listOf("reply", "dispatch"))),
            sessions = listOf("lamp page", "chair page").mapIndexed { i, n ->
                FleetSession(machine = "mini-1", sessionId = "s$i", name = n, cwd = "/home/user/shop", state = SessionState.Done, createdAt = System.currentTimeMillis() - 60_000, order = i.toLong())
            },
        ),
        mapOf("s0" to listOf(TranscriptEntry(1, "a1", role = "assistant", blocks = listOf(Block("text", "The lamp page is ready."))))),
    )

    private lateinit var koin: KoinApplication

    @Before
    fun start() {
        koin = koinApplication { modules(server.modules()) }
        compose()
        shown(hasText("lamp page"))
    }

    @After
    fun tearDown() = rule.endApp(koin)

    private fun compose() = rule.activityRule.scenario.onActivity { it.setContent { KoinIsolatedContext(koin) { PooltimeApp() } } }

    /** The phone is turned (or folded, or changes to dark): Android makes the screen anew. */
    private fun turn() {
        rule.activityRule.scenario.recreate()
        compose()
        rule.waitForIdle()
    }

    private fun shown(what: SemanticsMatcher) {
        rule.waitUntil(10_000) { rule.onAllNodes(what).fetchSemanticsNodes().isNotEmpty() }
        rule.waitForIdle()
    }

    private fun open() {
        DeepLinks.handle("pooltime://session/s0")
        shown(hasText("The lamp page is ready."))
    }

    /** Beside the list the session's pane got the focus by itself, and its text field raised the keyboard (seen on a device only). */
    @OptIn(ExperimentalMaterial3AdaptiveApi::class, ExperimentalMaterial3AdaptiveComponentOverrideApi::class)
    @Test
    @Config(qualifiers = "w891dp-h411dp-land-xxhdpi")
    fun theOpenPaneDoesNotTakeTheFocus() {
        val asked = mutableListOf<Boolean>()
        val panes = object : ThreePaneScaffoldOverride {
            @Composable
            override fun ThreePaneScaffoldOverrideScope.ThreePaneScaffold() {
                asked += scaffoldDirective.shouldAutoFocusCurrentDestination
            }
        }
        rule.activityRule.scenario.onActivity { it.setContent { CompositionLocalProvider(LocalThreePaneScaffoldOverride provides panes) { KoinIsolatedContext(koin) { PooltimeApp() } } } }
        rule.waitForIdle()
        assertEquals(setOf(false), asked.toSet())
    }

    /** The list stayed filtered with no field to show it: sessions seemed to be gone. */
    @Test
    fun aSearchIsStillThereAfterASession() {
        rule.onNodeWithContentDescription("Search").performClick()
        rule.onNode(hasSetTextAction()).performTextInput("lamp")
        rule.waitUntil(10_000) { rule.onAllNodes(hasText("chair page")).fetchSemanticsNodes().isEmpty() }
        open()
        rule.onNodeWithContentDescription("Back").performClick()
        shown(hasSetTextAction() and hasText("lamp"))
        rule.onNodeWithText("chair page").assertDoesNotExist()
        // The keyboard waits for a tap.
        rule.onNode(hasSetTextAction()).assertIsNotFocused()
        turn()
        shown(hasSetTextAction() and hasText("lamp"))
        // The icon closes the search, all of it.
        rule.onNodeWithContentDescription("Search").performClick()
        shown(hasText("chair page"))
    }
}
