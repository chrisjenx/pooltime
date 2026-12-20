package dev.pooltime.ui

import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import com.github.takahirom.roborazzi.captureRoboImage
import dev.pooltime.core.proto.ApprovalFile
import dev.pooltime.core.proto.FetchApproval
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.ui.screens.APPROVAL_CARD
import dev.pooltime.ui.screens.ApprovalCard
import dev.pooltime.ui.screens.SessionsScreen
import dev.pooltime.ui.theme.PooltimeTheme
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.koin.compose.KoinApplicationPreview
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/**
 * A fetch waiting for the owner: its card in the sessions list, with each file, the machines and
 * Approve / Deny. Screenshots go to `ui/build/outputs/roborazzi/approvals/` with
 * `-Proborazzi.test.record=true`.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w360dp-h740dp-xxhdpi")
class ApprovalCardTest {
    @get:Rule
    val rule = createComposeRule()

    private val now = System.currentTimeMillis()

    private val request = FetchApproval(
        id = "a0123456789abcdef",
        profile = "default",
        requester = "laptop",
        sessionName = "Fix login redirect",
        target = "mini-1",
        files = listOf(ApprovalFile("/Users/me/.claude-work/product-feedback/notes.md", 2_345)),
        reason = "it is in a Claude Code folder",
        createdAt = now - 60_000,
        expiresAt = now + 29 * 60_000,
    )

    @Test
    fun the_card_shows_the_request_and_answers_it() {
        val answers = mutableListOf<Pair<String, Boolean>>()
        rule.setContent {
            PooltimeTheme(ThemeMode.Light) {
                ApprovalCard(request, now, onAnswer = { a, ok -> answers += a.id to ok })
            }
        }
        rule.onNodeWithText("Fix login redirect on laptop asks for a file from mini-1").assertIsDisplayed()
        rule.onNodeWithText("/Users/me/.claude-work/product-feedback/notes.md · 3 KiB").assertIsDisplayed()
        rule.onNodeWithText("It is in a Claude Code folder · expires in 29 min").assertIsDisplayed()
        rule.onNodeWithText("Deny").performClick()
        rule.onNodeWithText("Approve").performClick()
        assertEquals(listOf(request.id to false, request.id to true), answers)
    }

    @Test
    fun the_list_shows_open_requests_above_the_sessions() {
        val snapshot = Snapshot(machines = FakeFleet.snapshot().machines, sessions = FakeFleet.sessions(now), approvals = listOf(request))
        rule.setContent {
            PooltimeTheme(ThemeMode.Light) {
                KoinApplicationPreview(application = { modules(FakeFleet.module(snapshot)) }) {
                    SessionsScreen(onOpen = {}, onNew = {}, onSettings = {})
                }
            }
        }
        rule.waitForIdle()
        rule.onRoot().captureRoboImage("build/outputs/roborazzi/approvals/list.png")
        rule.onNodeWithTag(APPROVAL_CARD).assertIsDisplayed()
        rule.onNodeWithText("File request").assertIsDisplayed()
    }
}
