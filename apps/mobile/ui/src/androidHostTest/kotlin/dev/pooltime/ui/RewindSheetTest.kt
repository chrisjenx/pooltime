package dev.pooltime.ui

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.width
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.onFirst
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.isDialog
import androidx.compose.ui.test.isPopup
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.unit.dp
import com.github.takahirom.roborazzi.captureRoboImage
import dev.pooltime.core.proto.Block
import dev.pooltime.core.proto.RewindMode
import dev.pooltime.core.proto.RewindOutcome
import dev.pooltime.core.proto.RewindPoint
import dev.pooltime.core.proto.RewindPoints
import dev.pooltime.core.proto.TranscriptEntry
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.rewind.RewindAvailability
import dev.pooltime.core.rewind.RewindDone
import dev.pooltime.core.rewind.RewindRunning
import dev.pooltime.core.rewind.RewindSheet
import dev.pooltime.core.rewind.RewindUi
import dev.pooltime.core.transcript.buildItems
import dev.pooltime.core.transcript.isoMs
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.screens.transcript.ItemRow
import dev.pooltime.ui.screens.transcript.LocalPromptActions
import dev.pooltime.ui.screens.transcript.PromptActions
import dev.pooltime.ui.screens.transcript.REWIND_CONFIRM
import dev.pooltime.ui.screens.transcript.REWIND_POINT
import dev.pooltime.ui.screens.transcript.RewindDoneBanner
import dev.pooltime.ui.screens.transcript.RewindErrorDialog
import dev.pooltime.ui.screens.transcript.RewindProgress
import dev.pooltime.ui.screens.transcript.RewindSheetContent
import dev.pooltime.ui.screens.transcript.Subagents
import dev.pooltime.ui.screens.transcript.doneText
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
 * Rewinding a session: the prompt picker, the choice of what to restore, the confirm step (with
 * uncovered files and a busy session), progress, the result and an error. Fake data only. Run with
 * `-Proborazzi.test.record=true` to write the screenshots to `ui/build/outputs/roborazzi/`.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h891dp-xxhdpi")
class RewindSheetTest {
    @get:Rule
    val rule = createComposeRule()

    private fun show(content: @Composable () -> Unit) = rule.setContent { PooltimeTheme(ThemeMode.Light) { content() } }

    private fun shot(name: String) = rule.onRoot().captureRoboImage("build/outputs/roborazzi/$name.png")

    private val now = isoMs("2026-12-13T17:40:00.000Z")!!
    private val compacted = RewindPoint(
        uuid = "p1", at = "2026-12-13T15:02:16.160Z", text = "Set up the project",
        conversationUnavailable = "it is from before the conversation was compacted", codeUnavailable = "it is from before the conversation was compacted",
    )
    private val first = RewindPoint(
        uuid = "p2", at = "2026-12-13T17:09:16.160Z", text = "Fix the login redirect and add a test",
        files = listOf("src/auth.rs", "tests/redirect.rs"), code = true,
        conversationUnavailable = "it is the session's first message: start a new session with it instead (its code can be restored)",
    )
    private val withImage = RewindPoint(
        uuid = "p3", at = "2026-12-13T17:21:16.160Z", text = "This screenshot shows the bug [Image #1]", images = 1,
        files = listOf("src/auth.rs", "../shared/config.toml"), uncovered = listOf("../shared/config.toml"), conversation = true, code = true,
    )
    private val latest = RewindPoint(
        uuid = "p4", at = "2026-12-13T17:38:16.160Z", text = "Now refactor the session store so it keeps one connection per machine and retries with a backoff",
        truncated = true, conversation = true, codeUnavailable = "Claude Code has no file snapshot for this message",
    )
    private val points = RewindPoints(sessionId = "s1", supported = true, ccVersion = "2.1.346", points = listOf(compacted, first, withImage, latest))

    private val dryRun = RewindOutcome(
        mode = RewindMode.Both, messageUuid = "p3", prompt = "This screenshot shows the bug",
        restore = listOf("src/auth.rs", "src/session/store.rs", "../shared/config.toml"), delete = listOf("tests/redirect.rs"),
        uncovered = listOf("../shared/config.toml"), dryRun = true,
    )

    private class Calls {
        val picked = ArrayList<String>()
        val chosen = ArrayList<RewindMode>()
        var confirmed = 0
        var dismissed = 0
    }

    private fun sheet(ui: RewindUi, calls: Calls = Calls(), width: Int = 411) = show {
        Surface(color = MaterialTheme.colorScheme.surfaceContainerLow, modifier = Modifier.width(width.dp)) {
            RewindSheetContent(
                ui, now,
                onPick = { calls.picked += it.uuid },
                onChoose = { calls.chosen += it },
                onConfirm = { calls.confirmed++ },
                onRetry = {},
                onBack = {},
                onDismiss = { calls.dismissed++ },
            )
        }
    }

    @Test
    fun pickerListsPromptsNewestFirstWithTimesFilesAndImages() {
        val calls = Calls()
        sheet(RewindUi(points = points, sheet = RewindSheet.Points()), calls)
        val rows = rule.onAllNodesWithTag(REWIND_POINT)
        rows.assertCountEquals(4)
        // Newest first, like Claude Code's.
        rows[0].assert(hasText("Now refactor the session store", substring = true))
        rows[3].assert(hasText("Set up the project", substring = true))
        rule.onNodeWithText("1m ago").assertIsDisplayed()
        rule.onNodeWithText("1 image").assertIsDisplayed()
        rule.onAllNodes(hasText("2 files changed", substring = true)).assertCountEquals(2)
        // Neither mode works: listed, not choosable, and it says why.
        rows[3].assertIsNotEnabled()
        rule.onNodeWithText("Can't rewind here: it is from before the conversation was compacted").assertExists()
        rows[1].assertIsEnabled().performClick()
        assertEquals(listOf("p3"), calls.picked)
        shot("rewind-picker")
    }

    @Test
    fun pickerSaysWhyAMachineCantRewind() {
        val u = RewindPoints(supported = false, unsupported = "rewind is tested with Claude Code 2.1.346 up to (not including) 2.2.0; this machine has 2.0.12")
        sheet(RewindUi(points = u, sheet = RewindSheet.Points()))
        rule.onNodeWithText("Rewind is tested with Claude Code", substring = true).assertIsDisplayed()
        rule.onAllNodesWithTag(REWIND_POINT).assertCountEquals(0)
        shot("rewind-picker-unsupported")
    }

    @Test
    fun modesOfTheFirstPromptOfferOnlyTheCode() {
        val calls = Calls()
        sheet(RewindUi(points = points, sheet = RewindSheet.Modes(first)), calls)
        rule.onNodeWithText("Restore code and conversation").assertIsDisplayed()
        rule.onNode(hasText("Restore conversation") and hasClickAction()).assertIsNotEnabled()
        rule.onNode(hasText("Restore code and conversation") and hasClickAction()).assertIsNotEnabled()
        rule.onAllNodesWithTagText("Not available: it is the session's first message").assertCountEquals(2)
        rule.onNode(hasText("Restore code", substring = false) and hasClickAction()).assertIsEnabled().performClick()
        assertEquals(listOf(RewindMode.Code), calls.chosen)
        rule.onNodeWithText("Never mind").performClick()
        assertEquals(1, calls.dismissed)
        shot("rewind-modes")
    }

    private fun androidx.compose.ui.test.junit4.ComposeContentTestRule.onAllNodesWithTagText(text: String) =
        onAllNodes(hasText(text, substring = true))

    @Test
    fun confirmListsTheFilesAndWarnsAboutWhatTheSafetyRefWontHold() {
        val calls = Calls()
        sheet(RewindUi(points = points, sheet = RewindSheet.Confirm(withImage, RewindMode.Both, preview = dryRun)), calls)
        rule.onNodeWithText("Restore 3 files").assertIsDisplayed()
        rule.onNodeWithText("Delete 1 file").assertIsDisplayed()
        rule.onNodeWithText("tests/redirect.rs").assertIsDisplayed()
        rule.onNodeWithText("The safety ref won't hold 1 file", substring = true).assertIsDisplayed()
        rule.onNodeWithText("git safety ref", substring = true).assertExists()
        rule.onNodeWithTag(REWIND_CONFIRM).assertIsEnabled().assert(hasText("Rewind")).performClick()
        assertEquals(1, calls.confirmed)
        shot("rewind-confirm-uncovered")
    }

    @Test
    fun aBusySessionOffersStopAndRewind() {
        sheet(RewindUi(points = points, sheet = RewindSheet.Confirm(withImage, RewindMode.Code, busy = true, preview = dryRun.copy(mode = RewindMode.Code, uncovered = emptyList()))))
        rule.onNodeWithText("Claude is mid-turn", substring = true).assertIsDisplayed()
        rule.onNodeWithTag(REWIND_CONFIRM).assert(hasText("Stop and rewind"))
        shot("rewind-confirm-busy")
    }

    @Test
    fun aFailedDryRunLeavesOnlyCheckAgainAndBack() {
        sheet(RewindUi(points = points, sheet = RewindSheet.Confirm(withImage, RewindMode.Code, busy = true, previewError = "mini-1: the agent did not answer")))
        rule.onNodeWithText("Couldn't check which files change", substring = true).assertIsDisplayed()
        rule.onNodeWithText("Check again").assertIsEnabled()
        rule.onNodeWithTag(REWIND_CONFIRM).assertIsNotEnabled()
        shot("rewind-confirm-dry-run-failed")
    }

    @Test
    fun theConfirmWaitsForTheDryRun() {
        sheet(RewindUi(points = points, sheet = RewindSheet.Confirm(withImage, RewindMode.Both, previewing = true)))
        rule.onNodeWithText("Checking which files change…").assertIsDisplayed()
        rule.onNodeWithTag(REWIND_CONFIRM).assertIsNotEnabled()
        shot("rewind-confirm-previewing")
    }

    @Test
    @Config(qualifiers = "w360dp-h640dp-xxhdpi", fontScale = 2.0f)
    fun confirmFitsACompactPhoneAtLargeText() {
        sheet(RewindUi(points = points, sheet = RewindSheet.Confirm(withImage, RewindMode.Both, busy = true, preview = dryRun)), width = 360)
        // The buttons stay on screen; the files scroll above them.
        rule.onNodeWithTag(REWIND_CONFIRM).assertIsDisplayed()
        shot("rewind-confirm-fs2")
    }

    @Test
    @Config(qualifiers = "w841dp-h701dp-xxhdpi")
    fun theSheetWorksBesideTheListOnAnUnfoldedFold() {
        // The detail pane of the list-detail split, with the picker over it.
        show {
            Row(Modifier.fillMaxSize()) {
                Box(Modifier.width(340.dp).fillMaxHeight())
                Surface(color = MaterialTheme.colorScheme.surfaceContainerLow, modifier = Modifier.weight(1f)) {
                    Column {
                        RewindProgress(RewindRunning(withImage, RewindMode.Both, force = false))
                        RewindSheetContent(RewindUi(points = points, sheet = RewindSheet.Confirm(withImage, RewindMode.Both, preview = dryRun)), now, {}, {}, {}, {}, {}, {})
                    }
                }
            }
        }
        rule.onNodeWithTag(REWIND_CONFIRM).assertIsDisplayed()
        shot("rewind-fold")
    }

    @Test
    fun progressAndTheResultWithTheSafetyRefToCopy() {
        val done = RewindDone(
            dryRun.copy(dryRun = false, safetyRef = "refs/pooltime/rewind/s1/20261213T173012.204Z", safetyCommit = "3f2c9a1b", restarted = true),
            withImage,
        )
        val copied = ArrayList<String>()
        var usedPrompt = 0
        show {
            Column(Modifier.width(411.dp)) {
                RewindProgress(RewindRunning(withImage, RewindMode.Both, force = true))
                RewindDoneBanner(done, onCopy = { copied += it }, onUsePrompt = {}, onDismiss = {})
                RewindDoneBanner(done.copy(placed = false), onCopy = {}, onUsePrompt = { usedPrompt++ }, onDismiss = {})
            }
        }
        rule.onNodeWithText("Rewinding to “This screenshot shows the bug [Image #1]”", substring = true).assertIsDisplayed()
        rule.onAllNodes(hasText("Its image wasn't put back", substring = true)).assertCountEquals(2)
        rule.onAllNodes(hasText("Copy")).onFirst().performClick()
        assertEquals(listOf("refs/pooltime/rewind/s1/20261213T173012.204Z"), copied)
        // Typed meanwhile: the text was kept, and the prompt is one tap away.
        rule.onNodeWithText("your text was kept", substring = true).assertIsDisplayed()
        rule.onNodeWithText("Use rewound prompt").performClick()
        assertEquals(1, usedPrompt)
        assertTrue(doneText(done).startsWith("Rewound the conversation and the code (restored 3 files, deleted 1 file)."))
        shot("rewind-progress-done")
    }

    @Test
    fun anErrorShowsTheAgentsWholeText() {
        val text = "mini-1: The files were restored; the work tree from before is kept in refs/pooltime/rewind/s1/20261213T173012.204Z (3f2c9a1); " +
            "the session was started again.: the conversation does not end at the cut"
        show { RewindErrorDialog(text, onCopy = {}, onDismiss = {}) }
        rule.onNodeWithText("The rewind failed").assertIsDisplayed()
        rule.onNodeWithText(text).assertIsDisplayed()
        rule.onNodeWithText("Copy").assertIsDisplayed()
        rule.onNode(isDialog()).captureRoboImage("build/outputs/roborazzi/rewind-error.png")
    }

    private fun hasCustomActions() = SemanticsMatcher.keyIsDefined(SemanticsActions.CustomActions)

    private fun prompt(uuid: String, text: String) = TranscriptEntry(offset = 1, uuid = uuid, at = "2026-12-13T17:21:16.160Z", role = "user", blocks = listOf(Block(type = Block.TEXT, text = text)))

    @Test
    fun aLongPressOnYourPromptOffersRewindToHere() {
        val items = buildItems(listOf(prompt("p3", "This screenshot shows the bug")))
        val asked = ArrayList<String>()
        show {
            CompositionLocalProvider(LocalPromptActions provides PromptActions(RewindAvailability.Available, running = false) { asked += it }) {
                Box(Modifier.width(411.dp)) { ItemRow(items.single(), LinkHandler { }, Subagents {}) }
            }
        }
        rule.onNodeWithText("This screenshot shows the bug").performTouchInput { longClick() }
        rule.onNodeWithText("Copy").assertIsDisplayed()
        rule.onNodeWithText("Rewind to here").assertIsDisplayed().performClick()
        assertEquals(listOf("p3"), asked)
    }

    @Test
    fun screenReadersReachThePromptActionsWithoutATapAction() {
        val items = buildItems(listOf(prompt("p3", "This screenshot shows the bug")))
        val asked = ArrayList<String>()
        var menus = 0
        show {
            CompositionLocalProvider(LocalPromptActions provides PromptActions(RewindAvailability.Available, running = false, onMenu = { menus++ }) { asked += it }) {
                Box(Modifier.width(411.dp)) { ItemRow(items.single(), LinkHandler { }, Subagents {}) }
            }
        }
        val bubble = rule.onNode(hasCustomActions())
        bubble.assert(SemanticsMatcher.keyNotDefined(SemanticsActions.OnClick))
        val actions = bubble.fetchSemanticsNode().config[SemanticsActions.CustomActions]
        assertEquals(listOf("Copy", "Rewind to here"), actions.map { it.label })
        rule.runOnUiThread { actions.last().action() }
        assertEquals(listOf("p3"), asked)
        // A long press opens the menu, and asks whether the machine can rewind (a fresh check).
        bubble.performTouchInput { longClick() }
        assertEquals(1, menus)
    }

    @Test
    fun beforeTheMachineReportsTheLongPressSaysSo() {
        val items = buildItems(listOf(prompt("p3", "This screenshot shows the bug")))
        show {
            CompositionLocalProvider(LocalPromptActions provides PromptActions(RewindAvailability.Unknown, running = false) {}) {
                Box(Modifier.width(411.dp)) { ItemRow(items.single(), LinkHandler { }, Subagents {}) }
            }
        }
        rule.onNodeWithText("This screenshot shows the bug").performTouchInput { longClick() }
        rule.onNodeWithText("Waiting for the session's machine", substring = true).assertIsDisplayed()
        rule.onNode(hasText("Rewind to here", substring = true) and hasClickAction()).assertIsNotEnabled()
    }

    @Test
    fun aLongPressSaysWhyAMachineCantRewind() {
        val items = buildItems(listOf(prompt("p3", "This screenshot shows the bug")))
        show {
            CompositionLocalProvider(LocalPromptActions provides PromptActions(RewindAvailability.Unavailable("Update pooltime on mini-2 to rewind its sessions from here."), running = false) {}) {
                Box(Modifier.width(411.dp)) { ItemRow(items.single(), LinkHandler { }, Subagents {}) }
            }
        }
        rule.onNodeWithText("This screenshot shows the bug").performTouchInput { longClick() }
        rule.onNodeWithText("Update pooltime on mini-2", substring = true).assertIsDisplayed()
        rule.onNode(hasText("Rewind to here", substring = true) and hasClickAction()).assertIsNotEnabled()
        rule.onNode(isPopup()).captureRoboImage("build/outputs/roborazzi/rewind-long-press-unavailable.png")
    }
}
