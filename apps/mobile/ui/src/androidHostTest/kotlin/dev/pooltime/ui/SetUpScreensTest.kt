package dev.pooltime.ui

import androidx.activity.compose.setContent
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasScrollAction
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeUp
import com.github.takahirom.roborazzi.captureScreenRoboImage
import dev.pooltime.core.DeepLinks
import dev.pooltime.core.notify.AppForeground
import dev.pooltime.core.proto.Activity
import dev.pooltime.core.proto.ActivityKind
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.NeedsYou
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.ui.screens.assistantRowTag
import dev.pooltime.ui.screens.board.ASSISTANT_PAGE
import dev.pooltime.ui.screens.setup.APPROVE
import dev.pooltime.ui.screens.setup.LEVELS
import dev.pooltime.ui.screens.setup.REPOSITORY
import dev.pooltime.ui.screens.setup.REPOSITORY_FIND
import dev.pooltime.ui.screens.setup.SET_UP_OFFER
import dev.pooltime.ui.screens.setup.SET_UP_PAGE
import dev.pooltime.ui.screens.setup.START_READING
import dev.pooltime.ui.screens.setup.WRONG_FIELD
import dev.pooltime.ui.screens.setup.areaTag
import dev.pooltime.ui.screens.setup.levelTag
import dev.pooltime.ui.screens.setup.settingUpTag
import io.ktor.http.HttpStatusCode
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.koin.compose.KoinIsolatedContext
import org.koin.core.KoinApplication
import org.koin.dsl.koinApplication
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/**
 * An assistant for the shop is set up in the whole app over a [FakeServer], from the session list to
 * its approval. Screenshots go to `ui/build/outputs/roborazzi/setup/` with `-Proborazzi.test.record=true`.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h914dp-xxhdpi")
class SetUpScreensTest {
    @get:Rule
    val rule = createAndroidComposeRule<androidx.activity.ComponentActivity>()

    private val now = System.currentTimeMillis()
    private val minute = 60_000L

    private fun session(id: String, name: String, project: String = "shop", at: Long = now - 20 * minute) = FleetSession(
        machine = "mini-1", sessionId = id, jobId = id, name = name, cwd = "/home/user/git/$project", projectDir = "/home/user/git/$project", project = "example/$project",
        state = SessionState.Working, activity = Activity(ActivityKind.Active), detail = "", createdAt = at, profile = "claude",
    )

    private val snapshot = Snapshot(
        machines = listOf(MachineInfo(name = "mini-1", online = true, capabilities = listOf("reply")), MachineInfo(name = "mini-2", online = true, capabilities = listOf("reply"))),
        sessions = listOf(session("coupons", "coupon rounding"), session("post", "the post about the move", "blog", now - 90 * minute)),
        serverCapabilities = listOf(ServerCapability.LISTS, ServerCapability.ASSISTANT_CHECK),
    )

    private fun checked(missing: String = "", more: String = "") =
        """{"project":"example/shop","profile":"claude","machine":"mini-1","says":"online, has the repository","has":true,"missing":[$missing],
            "machines":[{"name":"mini-1","says":"online, has the repository"},{"name":"mini-2","says":"online, gets the repository from GitHub first"}]$more}"""

    private val server = FakeServer(snapshot).apply {
        checked = checked()
        starts = {
            becomes("shop", list(READING))
            push(with())
            HttpStatusCode.OK to """{"id":"shop","machine":"mini-1","session":"shop-1"}"""
        }
    }

    /** The assistant wrote its page. */
    private fun writes(page: String = page()) = server.push(with(NeedsYou("one page to approve. Nothing starts before you do."))).also { _ -> server.becomes("shop", list("""{"state":"ready","started_at":${now - 4 * minute},"page":$page}""")) }

    /** The sessions with the assistant's own. */
    private fun with(needs: NeedsYou? = null) = snapshot.copy(sessions = snapshot.sessions + session("shop-1", "shop assistant").copy(needsYou = needs))

    private fun list(setup: String, running: String = "setting_up", messages: String = ""): JsonObject = Json.parseToJsonElement(
        """{"id":"shop","profile":"claude","project":"example/shop","rev":1,"now":$now,"about":{"title":"shop","assistant":"shop-1","running":"$running","stages":$STAGES},
            "areas":$AREAS,"setup":$setup,"questions":{},"requests":{},"messages":{$messages}}""",
    ).jsonObject

    private fun page(found: Int = 3) = """{"how":"your last 5 merged pull requests all went this way","stages":$STAGES,"levels":$DECIDES,"from":"12 open issues and 3 pull requests",
        "found":[${FOUND.take(found).joinToString(",")}],"sessions":[{"id":"coupons","name":"coupon rounding","watch":true},{"id":"zip","name":"postcode check","watch":true},{"id":"copy","name":"checkout copy","watch":false,"why":"you wrote in it today"}]}"""

    /** What it found is on the list, and it asks where to begin. */
    private fun approved(): JsonObject {
        fun of(text: String) = Json.parseToJsonElement(text)
        val found = """{"title":"Coupon can be used twice","words":"Coupon can be used twice","asked_at":$now,"stands":{"at":"not_started","line":"","since":$now}}"""
        val asks = """{"text":"What should I start with?","options":[{"label":"Coupon can be used twice"},{"label":"All three, one after the other"},{"label":"None of them for now"}],"pick":1,"at":$now,"open":true}"""
        return JsonObject(list("""{"state":"approved"}""", running = "on") + ("requests" to of("""{"R1":$found}""")) + ("questions" to of("""{"Q1":$asks}""")))
    }

    private lateinit var koin: KoinApplication

    @After
    fun tearDown() {
        rule.endApp(koin)
    }

    private fun show(theme: ThemeMode = ThemeMode.Light) {
        koin = koinApplication { modules(server.modules(theme)) }
        rule.activityRule.scenario.onActivity { it.setContent { KoinIsolatedContext(koin) { PooltimeApp() } } }
        shown("Assistants")
    }

    private fun until(what: String, done: () -> Boolean) {
        rule.waitUntil(what, 20_000) {
            rule.waitForIdle()
            done()
        }
        rule.waitForIdle()
    }

    private fun shown(text: String) = until(text) { rule.onAllNodesWithText(text, substring = true).fetchSemanticsNodes().isNotEmpty() }
    private fun tagged(tag: String) = until(tag) { rule.onAllNodesWithTag(tag).fetchSemanticsNodes().isNotEmpty() }
    private fun says(tag: String, text: String) = until("$tag: $text") { rule.onAllNodes(hasTestTag(tag) and hasText(text, substring = true)).fetchSemanticsNodes().isNotEmpty() }
    private fun gone(tag: String) = until("no $tag") { rule.onAllNodesWithTag(tag).fetchSemanticsNodes().isEmpty() }
    private fun shot(name: String) = rule.waitForIdle().let { captureScreenRoboImage("build/outputs/roborazzi/setup/$name.png") }

    /** Once it takes a tap. */
    private fun press(tag: String, text: String) {
        says(tag, text)
        until("$text takes a tap") { runCatching { rule.onNodeWithTag(tag).assertIsEnabled() }.isSuccess }
        rule.onNodeWithTag(tag).performClick()
    }

    private fun pick(level: String) {
        until("it takes a tap") { runCatching { rule.onNodeWithTag(levelTag(level)).assertIsEnabled() }.isSuccess }
        rule.onNodeWithTag(levelTag(level)).performClick()
        gone(LEVELS)
    }

    private fun sent(path: String) = server.sent.filter { it.substringBefore(" ") == path }.map { Json.parseToJsonElement(it.substringAfter(' ')).jsonObject }

    private fun started(): JsonObject = until("the start") { sent("/assistants").isNotEmpty() }.let { sent("/assistants").single() }

    private fun openStart() {
        rule.onNodeWithTag(SET_UP_OFFER).performClick()
        tagged(START_READING)
    }

    /** The app opens on the page to approve, from the list. */
    private fun openPage(page: String = page(), theme: ThemeMode = ThemeMode.Light) {
        writes(page)
        show(theme)
        tagged(settingUpTag("example/shop"))
        rule.onNodeWithTag(settingUpTag("example/shop")).performClick()
        tagged(APPROVE)
    }

    @Test
    fun fromTheListToAnApprovedAssistant() {
        show()
        rule.onNodeWithText("Set up an assistant for shop").assertIsDisplayed()
        shot("list-offer")
        openStart()
        shown("Online, has the repository")
        rule.onNodeWithText("example/shop").assertIsDisplayed()
        press(START_READING, "Start reading")
        until("the start") { sent("/assistants").size == 1 }
        assertEquals(setOf("profile", "project", "machine"), started().keys)
        // It reads: its page takes the place of the start.
        shown("It only reads, for a few minutes")
        rule.onNodeWithText("Assistant for shop").assertIsDisplayed()
        rule.onNodeWithTag(APPROVE).assertDoesNotExist()
        shot("reading")
        rule.onNodeWithContentDescription("Back").performClick()
        shown("Reading, then one page to approve")
        // In no other group.
        rule.onNodeWithText("shop assistant").assertDoesNotExist()
        shot("list-reading")
        writes()
        shown("Ready: one page for you to approve")
        shot("list-ready")
        rule.onNodeWithTag(settingUpTag("example/shop")).performClick()
        tagged(APPROVE)
        shown("Nothing starts until you approve")
        server.setsUp = { id, path, _ -> if (path == "/setup/approve") server.becomes(id, approved()).also { server.push(with()) } }
        if (rule.onAllNodes(hasTestTag(APPROVE) and hasText("See all levels")).fetchSemanticsNodes().isNotEmpty()) rule.onNodeWithTag(APPROVE).performClick()
        press(APPROVE, "Approve and start")
        // The same place is the assistant now.
        tagged(ASSISTANT_PAGE)
        val yes = sent("/lists/shop/setup/approve").single()
        assertEquals(Json.parseToJsonElement(page()), yes["shown"])
        assertEquals(0, yes["levels"]!!.jsonArray.size)
        shown("What should I start with?")
        rule.onNodeWithText("shop assistant").assertIsDisplayed()
        shot("approved")
        rule.onNodeWithContentDescription("Back").performClick()
        tagged(assistantRowTag("shop"))
        rule.onNodeWithText("Set up another assistant").assertIsDisplayed()
        shot("list-another")
    }

    /** On a phone where they don't fit: no tap before the last level was on the screen says yes. */
    @Test
    @Config(qualifiers = "w360dp-h560dp-xhdpi")
    fun approveStaysShutUntilAllLevelsWereOnTheScreen() {
        openPage()
        says(APPROVE, "See all levels")
        rule.onNodeWithText("Approve and start").assertDoesNotExist()
        shot("small-shut")
        // Not with most of them either: the last is where it ends.
        rule.onNodeWithTag(areaTag("money")).performScrollTo()
        rule.onNodeWithText("Approve and start").assertDoesNotExist()
        var taps = 0
        while (rule.onAllNodesWithText("See all levels").fetchSemanticsNodes().isNotEmpty()) {
            assertTrue("it leads to them", taps++ < 6)
            assertEquals(emptyList<Any>(), sent("/lists/shop/setup/approve"))
            rule.onNodeWithTag(APPROVE).performClick()
            rule.waitForIdle()
        }
        rule.onNodeWithTag(areaTag("irreversible")).assertIsDisplayed()
        // A tap too many, meant for the scrolling, isn't a yes.
        rule.onNodeWithTag(APPROVE).assertIsNotEnabled()
        shot("small-open")
        press(APPROVE, "Approve and start")
        until("the yes") { sent("/lists/shop/setup/approve").size == 1 }
    }

    /** Another page than the one they read is shut again. */
    @Test
    @Config(qualifiers = "w360dp-h560dp-xhdpi")
    fun aNewPageIsReadAnew() {
        openPage()
        repeat(6) { if (rule.onAllNodesWithText("See all levels").fetchSemanticsNodes().isNotEmpty()) rule.onNodeWithTag(APPROVE).performClick().also { rule.waitForIdle() } }
        says(APPROVE, "Approve and start")
        writes(page(found = 1))
        until("the new one") { rule.onAllNodesWithText("Product images load slowly").fetchSemanticsNodes().isEmpty() }
        press(APPROVE, "Read it again")
        says(APPROVE, "See all levels")
        assertEquals(emptyList<Any>(), sent("/lists/shop/setup/approve"))
    }

    /** Also where all of it fits: they are told, and the yes takes another tap. */
    @Test
    fun aPageThatChangesUnderThemSaysSo() {
        openPage()
        says(APPROVE, "Approve and start")
        writes(page(found = 1))
        shown("The page changed: read it again.")
        rule.onNodeWithText("Approve and start").assertDoesNotExist()
        shot("page-anew")
        press(APPROVE, "Read it again")
        rule.onNodeWithTag(APPROVE).assertIsNotEnabled()
        press(APPROVE, "Approve and start")
        until("the yes") { sent("/lists/shop/setup/approve").size == 1 }
        assertEquals(1, sent("/lists/shop/setup/approve").single()["shown"]!!.jsonObject["found"]!!.jsonArray.size)
    }

    /** One project in two profiles: two rows, each its own. */
    @Test
    fun theSameRepositoryInTwoProfiles() {
        writes()
        server.becomes("other", JsonObject(list("""{"state":"failed","why":"it ended"}""") + Json.parseToJsonElement("""{"id":"other","profile":"work"}""").jsonObject))
        show()
        shown("Ready: one page for you to approve")
        rule.onNodeWithText("No page: it ended").performClick()
        shown("There is no page: it ended.")
    }

    @Test
    fun aLevelIsChangedBeforeTheYes() {
        openPage()
        shot("page")
        rule.onNodeWithTag(areaTag("merge")).performScrollTo().performClick()
        tagged(LEVELS)
        // Not by a second tap on the row.
        rule.onNodeWithTag(levelTag("all")).assertIsNotEnabled()
        shown("Set from how you worked: you merged your last 14 fixes without changing anything.")
        shot("levels")
        pick("ask")
        shown("You changed it, from “ask about some”")
        shot("page-changed")
        // More money takes a limit: it isn't to be had here.
        rule.onNodeWithTag(areaTag("money")).performScrollTo().performClick()
        tagged(LEVELS)
        rule.onNodeWithTag(levelTag("all")).assertDoesNotExist()
        shown("set a limit")
        pick("ask")
        rule.onNode(hasScrollAction()).performTouchInput { swipeUp() }
        rule.onNodeWithText("Leaves alone").performScrollTo()
        shot("page-end")
        press(APPROVE, "Approve and start")
        until("the yes") { sent("/lists/shop/setup/approve").size == 1 }
        assertEquals("""[{"area":"merge","level":"ask","does":"It asks you before every merge."}]""", sent("/lists/shop/setup/approve").single()["levels"].toString())
    }

    @Test
    fun whatIsWrongGoesToTheAssistant() {
        openPage()
        rule.onNodeWithText("Something is wrong…").performClick()
        tagged(WRONG_FIELD)
        rule.onNodeWithTag(WRONG_FIELD).performTextInput("We release on Fridays")
        shot("wrong")
        server.setsUp = { id, _, body -> server.becomes(id, list(READING, messages = """"M1":{"text":${body["text"]},"at":$now,"of_page":true}""")) }
        rule.onNodeWithText("Tell it").performClick()
        shown("It corrects the page from what you wrote")
        rule.onNodeWithText("You wrote: “We release on Fridays”").assertIsDisplayed()
        shot("corrects")
        assertEquals("We release on Fridays", sent("/lists/shop/setup/wrong").single()["text"]!!.jsonPrimitive.content)
    }

    /** What they wrote and didn't send holds the yes back: it would be lost. */
    @Test
    fun anUnsentRemarkHoldsTheYesBack() {
        openPage()
        rule.onNodeWithText("Something is wrong…").performClick()
        rule.onNodeWithTag(WRONG_FIELD).performTextInput("No")
        rule.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.Dismiss)).performSemanticsAction(SemanticsActions.Dismiss)
        gone(WRONG_FIELD)
        shown("Send that, or clear it")
        rule.onNodeWithTag(APPROVE).assertIsNotEnabled()
    }

    @Test
    fun aRefusedYesSaysWhy() {
        openPage()
        server.refusalStatus = HttpStatusCode.Conflict
        server.refusal = "the page changed"
        press(APPROVE, "Approve and start")
        shown("Not approved: the page changed meanwhile. Look at it again.")
        rule.onNodeWithTag(SET_UP_PAGE).assertIsDisplayed()
    }

    @Test
    fun itIsStopped() {
        server.becomes("shop", list(READING))
        show()
        tagged(settingUpTag("example/shop"))
        rule.onNodeWithTag(settingUpTag("example/shop")).performClick()
        shown("It only reads")
        server.setsUp = { id, _, _ -> server.lists.remove(id) }
        rule.onNodeWithContentDescription("Actions").performClick()
        rule.onNodeWithText("Stop setting it up").performClick()
        rule.onNodeWithText("Stop reading shop?").assertIsDisplayed()
        shot("stop")
        rule.onNodeWithText("Stop").performClick()
        gone(settingUpTag("example/shop"))
        rule.onNodeWithTag(SET_UP_OFFER).assertIsDisplayed()
        assertEquals("""{"running":"off","unapproved":true}""", sent("/lists/shop").single().toString())
    }

    @Test
    fun oneThatFailedIsStartedAgain() {
        server.becomes("shop", list("""{"state":"failed","why":"its session ended before it wrote one"}"""))
        show()
        shown("No page: its session ended before it wrote one")
        rule.onNodeWithTag(settingUpTag("example/shop")).performClick()
        shown("There is no page: its session ended before it wrote one.")
        shot("failed")
        rule.onNodeWithText("Start again").performClick()
        shown("It only reads, for a few minutes")
        assertEquals("true", started()["again"].toString())
    }

    /** A page this app can't read for what it is takes no yes from here. */
    @Test
    fun aNewerPageTakesNoYes() {
        writes(page().replaceFirst("{", """{"trusts":true,"""))
        show()
        tagged(settingUpTag("example/shop"))
        rule.onNodeWithTag(settingUpTag("example/shop")).performClick()
        shown("This page was written by a newer pooltime.")
        rule.onNodeWithTag(APPROVE).assertDoesNotExist()
    }

    /** Each thing that can be missing, in the server's words, with what to do; those that stop leave no start. */
    @Test
    fun whatIsMissingHasItsWords() {
        show()
        openStart()
        shown("Online, has the repository")
        for ((what, says, todo) in STOPS) {
            server.checked = """{"project":"example/shop","profile":"claude","missing":[{"what":"$what","stops":true,"says":"$says","todo":"$todo"}]}"""
            lookAgain()
            shown(says)
            if (todo.isNotEmpty()) rule.onNodeWithText(todo, substring = true).performScrollTo().assertIsDisplayed()
            rule.onNodeWithText("First it only reads", substring = true).assertDoesNotExist()
            says(START_READING, "Look again")
            shot("missing-$what")
        }
        // One that this app doesn't know.
        server.checked = checked("""{"what":"moon","says":"The moon is missing."}""")
        lookAgain()
        shown("The moon is missing.")
        says(START_READING, "Look again")
        assertEquals(emptyList<Any>(), sent("/assistants"))
    }

    /** Away and back: it is looked up anew, with the button or without. */
    private fun lookAgain() {
        rule.onNodeWithContentDescription("Close").performClick()
        tagged(SET_UP_OFFER)
        openStart()
    }

    @Test
    fun aFolderIsTrustedOnlyWithItsNameOnTheScreen() {
        val trust = """{"what":"trust","stops":false,"says":"$TRUST"}"""
        val plugin = """{"what":"plugin","stops":false,"says":"Starting also adds the pooltime plugin to Claude Code on mini-1."}"""
        server.checked = checked("$GITHUB,$trust,$plugin", ""","prepare":{"trust":"~/git/shop","plugin":true}""")
        show()
        openStart()
        shown(TRUST)
        rule.onNodeWithText("GitHub isn't signed in on mini-1.", substring = true).assertIsDisplayed()
        shot("trust-github")
        while (rule.onAllNodesWithText("Show the rest").fetchSemanticsNodes().isNotEmpty()) rule.onNodeWithTag(START_READING).performClick().also { rule.waitForIdle() }
        shot("trust-end")
        rule.onNodeWithText("Starting also adds the pooltime plugin", substring = true).assertIsDisplayed()
        press(START_READING, "Trust the folder and start reading")
        assertEquals("""{"trust":"~/git/shop","plugin":true}""", started()["prepare"].toString())
    }

    @Test
    fun theListOfAnEarlierOneIsKeptOrNot() {
        server.checked = checked(more = ""","before":{"list":"old","open":4}""")
        show()
        openStart()
        shown("with 4 open things on its list")
        rule.onNodeWithText("Start with an empty list").assertIsDisplayed()
        shot("had-one")
        press(START_READING, "Go on with that list")
        assertEquals("true", started()["keep"].toString())
    }

    @Test
    fun aStartThatIsRefusedSaysWhy() {
        server.starts = { HttpStatusCode.Conflict to """{"error":"mini-1 went offline"}""" }
        show()
        openStart()
        press(START_READING, "Start reading")
        shown("It didn't start: mini-1 went offline.")
        says(START_READING, "Try again")
        shot("refused")
    }

    @Test
    fun anotherRepositoryIsChosenOrTyped() {
        show()
        openStart()
        shown("Online, has the repository")
        rule.onNodeWithTag(REPOSITORY).performClick()
        tagged(REPOSITORY_FIND)
        rule.onNodeWithText("example/blog").assertIsDisplayed()
        shot("repositories")
        rule.onNodeWithTag(REPOSITORY_FIND).performTextInput("https://github.com/example/Mail")
        rule.onNodeWithText("from GitHub").performClick()
        gone(REPOSITORY_FIND)
        until("it is asked about") { server.checks.any { "example/mail" in it } }
        rule.onNodeWithText("example/mail").assertIsDisplayed()
    }

    @Test
    fun theOfferIsHidden() {
        show()
        rule.onNodeWithText("Set up an assistant for shop").performTouchInput { longClick() }
        rule.onNodeWithText("Hide").performClick()
        gone(SET_UP_OFFER)
        rule.onNodeWithText("Assistants").assertDoesNotExist()
        shown("Settings can show it again")
    }

    /** They wait on the page for it: no banner says over it that it is there. */
    @Test
    fun thePageOnTheScreenIsNoNews() {
        server.push(with())
        server.becomes("shop", list("""{"state":"reading","started_at":${now - 4 * minute}}"""))
        AppForeground.set(true)
        show()
        tagged(settingUpTag("example/shop"))
        rule.onNodeWithTag(settingUpTag("example/shop")).performClick()
        tagged(SET_UP_PAGE)
        rule.mainClock.autoAdvance = false
        writes()
        repeat(200) {
            Thread.sleep(5)
            rule.mainClock.advanceTimeBy(50)
            assertEquals(0, rule.onAllNodes(hasText("needs you", substring = true) and hasAnyAncestor(hasTestTag(WAITING_CUE))).fetchSemanticsNodes().size)
        }
        rule.mainClock.autoAdvance = true
        tagged(APPROVE)
    }

    /** From the notification. */
    @Test
    fun theNotificationOpensThePage() {
        writes()
        show()
        tagged(settingUpTag("example/shop"))
        DeepLinks.handle("pooltime://session/shop-1")
        tagged(APPROVE)
    }

    @Test
    @Config(qualifiers = "w411dp-h914dp-xxhdpi", fontScale = 2f)
    fun largeText() {
        show()
        shot("large-list")
        openStart()
        shown("Online, has the repository")
        shot("large-start")
        writes()
        shown("Nothing starts until you approve")
        shot("large-page")
        rule.onNodeWithTag(areaTag("merge")).performScrollTo()
        shot("large-levels")
    }

    @Test
    fun dark() {
        openPage(theme = ThemeMode.Dark)
        shot("dark-page")
        rule.onNodeWithContentDescription("Back").performClick()
        shown("Ready: one page for you to approve")
        shot("dark-list")
    }

    @Test
    @Config(qualifiers = "w884dp-h1104dp-xhdpi")
    fun wide() {
        openPage()
        shot("wide-page")
        says(APPROVE, "Approve and start")
    }

    private companion object {
        val READING = """{"state":"reading","started_at":${System.currentTimeMillis()},"looked":{"github":true,"issues":12,"pulls":3,"sessions":3}}"""
        const val STAGES = """[{"name":"asked","group":"waiting"},{"name":"building","group":"moving"},{"name":"2 checks pass","group":"moving","check":"pr-checks"},{"name":"merged","group":"moving","check":"pr-merged"},{"name":"released","group":"done"}]"""
        const val TRUST = "Claude Code on mini-1 doesn't trust the folder ~/git/shop yet, and starts sessions only in folders it trusts. Starting trusts it: sessions there may then run what is in the repository."
        const val GITHUB = """{"what":"github","stops":false,"says":"GitHub isn't signed in on mini-1. Without it the assistant can't see your issues and pull requests, or whether something is merged.","todo":"In a terminal: pooltime ssh mini-1, then gh auth login --insecure-storage"}"""
        val STOPS = listOf(
            Triple("no_machine", "An assistant runs on a second Mac that stays on, so that it goes on while the one you work at sleeps. You have no other machine in pooltime yet.", "Add a Mac: pooltime fleet onboard you@that-mac"),
            Triple("no_mac", "An assistant needs a Mac that takes messages between sessions, and box-1 is not one.", "Add a Mac: pooltime fleet onboard you@that-mac"),
            Triple("offline", "mini-1 is offline, and an assistant can't run on the machine you work at.", "Turn it on: this goes on by itself then."),
            Triple("too_old", "pooltime on mini-1 is too old: only a newer one can hold an assistant to reading.", "Update all machines: pooltime fleet update"),
            Triple("profile", "No Mac that could run it has your Claude Code profile claude.", "Add it on that Mac: pooltime agent set --profile DIR"),
            Triple("no_copy", "No Mac that could run it has example/shop, or can get it from GitHub.", "Clone it there, then look again."),
            Triple("address", "An assistant can't reach pooltime's server yet: that needs a public https address, as Claude Code calls no other.", "How to give it one: https://github.com/chrisjenx/pooltime/blob/main/docs/remote-access.md"),
            Triple("answer", "mini-1 did not answer.", ""),
        )

        private class A(val id: String, val name: String, val ask: Pair<String, String>, val some: Pair<String, String>?, val all: Pair<String, String>, val note: String? = null)

        private const val FIX = "A fix repairs what is broken and adds or changes nothing else."
        private val ALL = listOf(
            A("merge", "Merging", "It asks you before every merge." to "before every merge", "It merges fixes once all checks are green, and tells you. Anything else it still asks you about." to "merges fixes, once all checks are green", "It merges everything once all checks are green and another session has reviewed it, and tells you." to "merges everything, once checked and reviewed", "$FIX What the repository itself demands, such as a review by somebody else, always holds."),
            A("release", "Releases", "It asks you before every release." to "before every release", "It releases fixes once all checks are green, and tells you. Anything new it still asks you about." to "fixes, once all checks are green", "It makes every release once all checks are green, and tells you." to "every release, once all checks are green", FIX),
            A("look", "Visible changes", "It shows you pictures first, also for a fix." to "shows you pictures first, also for a fix", "It goes ahead with what matches pictures you approved. Anything else it still shows you first." to "asks unless it matches approved pictures", "It goes ahead, and shows you the pictures afterwards." to "shows you the pictures afterwards"),
            A("start", "Starting work", "What it finds waits for you. What you ask for starts at once." to "what it finds waits for you", "It starts fixes it finds. Anything else it finds waits for you." to "starts fixes it finds", "It starts whatever it finds." to "starts whatever it finds", FIX),
            A("cleanup", "Cleaning up", "It asks you before it removes any session." to "before it removes any session", "It removes its own finished sessions, never yours." to "removes its own finished sessions", "It removes finished sessions, also ones you started." to "removes finished sessions, also yours", "Removing takes a session off your list, with the copy of the code it made for itself, never your own folder. One with work that isn't pushed stays."),
            A("money", "Spending money", "It asks you before it spends anything beyond your Claude plan." to "anything beyond your Claude plan", null, "It spends up to the limit you set for 30 days, and tells you." to "up to the limit you set"),
            A("irreversible", "Can't be undone", "It asks you before each thing that can't be undone, such as deleting data." to "before it deletes data or the like", null, "It says first what it will do, and does it a day later unless you say no." to "says it a day before, and waits for a no"),
        )
        private fun offered(level: String, name: String, w: Pair<String, String>) = """{"level":"$level","name":"$name","does":"${w.first}","brief":"${w.second}"}"""
        val AREAS = ALL.joinToString(",", "[", "]") { a ->
            val o = listOfNotNull(offered("ask", "ask me", a.ask), a.some?.let { offered("some", "ask about some", it) }, offered("all", "don't ask", a.all))
            """{"area":"${a.id}","name":"${a.name}","level":"${if (a.id == "cleanup") "some" else "ask"}","offered":$o,"note":${a.note?.let { "\"$it\"" }}}"""
        }
        val DECIDES = ALL.joinToString(",", "[", "]") { a ->
            val some = a.id in setOf("merge", "cleanup")
            val why = if (a.id == "merge") "you merged your last 14 fixes without changing anything" else ""
            val suggests = if (a.id == "release") ""","suggests":{"level":"all","does":"${a.all.first}"}""" else ""
            """{"area":"${a.id}","name":"${a.name}","level":"${if (some) "some" else "ask"}","does":"${(if (some) a.some!! else a.ask).first}","why":"$why","kept":false$suggests}"""
        }
        val FOUND = listOf(
            """{"title":"Coupon can be used twice","words":"Coupon can be used twice","link":"https://github.com/example/shop/issues/188"}""",
            """{"title":"Product images load slowly","words":"Product images load slowly","link":"https://github.com/example/shop/issues/171"}""",
            """{"title":"Postcode check: get it reviewed and merged","words":"pull request, quiet for 9 days","link":"https://github.com/example/shop/pull/204"}""",
        )
    }
}
