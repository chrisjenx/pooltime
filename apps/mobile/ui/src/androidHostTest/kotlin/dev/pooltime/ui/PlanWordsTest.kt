package dev.pooltime.ui

import androidx.compose.foundation.layout.Column
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.remember
import androidx.compose.ui.test.junit4.StateRestorationTester
import androidx.compose.ui.test.junit4.createComposeRule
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

    private val written = PlanWords("Not the lamp", open = true)

    /** Write about plan p1, which came while the screen was open; make the screen anew with plan [next] there from the start, and say what stands there. */
    private fun after(next: String): PlanWords {
        var plan = "p1"
        lateinit var words: MutableState<PlanWords>
        val restore = StateRestorationTester(rule)
        var first = true
        restore.setContent {
            val late = remember { first.also { first = false } }
            if (late) Column { words = rememberPlanWords(plan) } else words = rememberPlanWords(plan)
        }
        rule.runOnIdle {
            words.value = written
            plan = next
        }
        restore.emulateSavedInstanceStateRestore()
        return rule.runOnIdle { words.value }
    }

    @Test
    fun theyStayInATurnedPhone() = assertEquals(written, after("p1"))

    @Test
    fun theyAreNeverAnotherPlans() = assertEquals(PlanWords(), after("p2"))
}
