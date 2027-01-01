package dev.pooltime.ui

import androidx.compose.foundation.layout.Column
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.test.junit4.createComposeRule
import dev.pooltime.core.drafts.PlanDraft
import dev.pooltime.ui.screens.transcript.PlanWords
import dev.pooltime.ui.screens.transcript.rememberPlanWords
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

/** What is being written about a plan. Its dialog itself is only seen on a device: with a text field in one, Robolectric never rests. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], qualifiers = "w411dp-h891dp-xxhdpi")
class PlanWordsTest {
    @get:Rule
    val rule = createComposeRule()

    /** As the session keeps it outside the card. */
    private var saved: PlanDraft? = null

    /** The plan on the card (none: it is away), and whether the composer stands at another place. */
    private val plan = mutableStateOf<String?>("p1")
    private val elsewhere = mutableStateOf(false)
    private var words: PlanWords? = null

    private fun show() = rule.setContent {
        val id = plan.value
        words = null
        if (id != null) {
            if (elsewhere.value) Column { words = rememberPlanWords(id, { saved?.takeIf { s -> s.callId == it } }, { saved = it }) }
            else words = rememberPlanWords(id, { saved?.takeIf { s -> s.callId == it } }, { saved = it })
        }
    }

    private fun write() = rule.runOnIdle { words!!.change("Not the lamp", open = true) }
    private fun now() = rule.runOnIdle { words!!.now }
    private val written = PlanDraft("p1", "Not the lamp", open = true)

    @Test
    fun theyStayWhileTheCardIsAway() {
        show()
        write()
        rule.runOnIdle { plan.value = null }
        rule.runOnIdle { plan.value = "p1" }
        assertEquals(written, now())
    }

    @Test
    fun theyStayWhenTheComposerMoves() {
        show()
        write()
        rule.runOnIdle { elsewhere.value = true }
        assertEquals(written, now())
    }

    /** The phone may be too full to keep the answer. */
    @Test
    fun theyStayWhenTheyAreSent() {
        show()
        write()
        val sent = ArrayList<String>()
        rule.runOnIdle { words!!.send { sent += it } }
        assertEquals(listOf("No, keep planning: Not the lamp"), sent)
        assertEquals(written.copy(open = false), now())
        assertEquals(now(), saved)
    }

    @Test
    fun theyAreNeverAnotherPlans() {
        show()
        write()
        rule.runOnIdle { plan.value = "p2" }
        assertEquals(PlanDraft("p2"), now())
    }
}
