package dev.pooltime.core

import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.lists.Lists
import dev.pooltime.core.lists.SetUps
import dev.pooltime.core.lists.Turn
import dev.pooltime.core.lists.TurnBox
import dev.pooltime.core.lists.Turns
import dev.pooltime.core.lists.parseChecked
import dev.pooltime.core.lists.parseList
import dev.pooltime.core.lists.settingUp
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.net.DispatchRequest
import dev.pooltime.core.net.JoinRequest
import dev.pooltime.core.net.ReplyRequest
import dev.pooltime.core.proto.ListAnswerRequest
import dev.pooltime.core.proto.ListMessageRequest
import dev.pooltime.core.proto.MoveRequest
import dev.pooltime.core.proto.PromptAnswer
import dev.pooltime.core.proto.TunnelRequest
import dev.pooltime.core.proto.UploadCreate
import dev.pooltime.core.outbox.After
import dev.pooltime.core.outbox.DialogAnswer
import dev.pooltime.core.outbox.ShownOption
import dev.pooltime.core.outbox.ShownQuestion
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.JoinCode
import dev.pooltime.core.proto.PastedImage
import dev.pooltime.core.proto.RewindMode
import dev.pooltime.core.proto.RewindRequest
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.push.PushCaps
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.NotificationPrefs
import dev.pooltime.core.repo.SessionsState
import io.ktor.client.engine.mock.MockEngine
import io.ktor.client.engine.mock.MockEngineConfig
import io.ktor.client.engine.mock.respond
import io.ktor.http.HttpMethod
import io.ktor.http.HttpStatusCode
import io.ktor.http.content.TextContent
import io.ktor.http.fullPath
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import kotlinx.serialization.KSerializer
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import java.io.File
import kotlin.test.Test
import kotlin.test.assertEquals

/**
 * Everything the app sends, as the app writes it, kept as an example that the server's real routes
 * are given (`tests/it/mobile_requests.rs`). `UPDATE_MOBILE_FIXTURES=1` writes it.
 */
@OptIn(ExperimentalCoroutinesApi::class, kotlinx.serialization.ExperimentalSerializationApi::class)
class RequestsTest {
    private val fixtures = File("src/commonTest/fixtures")

    @Test
    fun whatTheAppSendsIsInTheExample() = runTest {
        Dispatchers.setMain(UnconfinedTestDispatcher(testScheduler))
        try {
            val sent = linkedSetOf<JsonObject>()
            val list = File(fixtures, "list_setup.json").readText()
            val engine = MockEngine(MockEngineConfig().apply {
                dispatcher = UnconfinedTestDispatcher(testScheduler)
                addHandler { req ->
                    val path = req.url.fullPath.removePrefix("/fleet/v1")
                    sent += JsonObject(
                        listOfNotNull(
                            "method" to JsonPrimitive(req.method.value),
                            "path" to JsonPrimitive(path),
                            (req.body as? TextContent)?.let { "body" to FleetJson.parseToJsonElement(it.text) },
                        ).toMap(),
                    )
                    // Only what is asked is kept: every call fails after it, but for those that make the next one.
                    when {
                        req.method == HttpMethod.Get && path == "/lists" -> respond("""{"lists":[{"id":"l1","rev":99}]}""")
                        req.method == HttpMethod.Get && path == "/lists/l1" -> respond(list)
                        else -> respond("{}", HttpStatusCode.InternalServerError)
                    }
                }
            })
            val api = FleetApi(engine, "https://fleet.example.lan:3470", "ptf_t")
            calls(api)
            lists(api, sent)
            // A field that no call here sets is one the server is never given.
            for ((route, type) in typed) {
                val bodies = sent.filter { it["path"].toString().trim('"').endsWith(route) }.mapNotNull { it["body"] as? JsonObject }
                val fields = (0 until type.descriptor.elementsCount).map(type.descriptor::getElementName)
                assertEquals(emptyList(), fields - bodies.flatMap { it.keys }.toSet(), "no call sets these of $route")
            }
            write(sent.sortedBy { "${it["path"]} ${it["method"]} ${it["body"]}" })
        } finally {
            Dispatchers.resetMain()
        }
    }

    /** The requests that have a type, by the end of their route. */
    private val typed: Map<String, KSerializer<*>> = mapOf(
        "/join" to JoinRequest.serializer(),
        "/dispatch" to DispatchRequest.serializer(),
        "/reply" to ReplyRequest.serializer(),
        "/prompt" to PromptAnswer.serializer(),
        "/rewind" to RewindRequest.serializer(),
        "/move" to MoveRequest.serializer(),
        "/uploads" to UploadCreate.serializer(),
        "/tunnels" to TunnelRequest.serializer(),
        "/answer" to ListAnswerRequest.serializer(),
        "/messages" to ListMessageRequest.serializer(),
    )

    /** Each call of [FleetApi], with everything it can carry. */
    private suspend fun calls(api: FleetApi) {
        val image = PastedImage(1, "png", "aGk=")
        val shown = ShownQuestion("Which store?", listOf(ShownOption("SQLite", "One file")))
        val prefs = NotificationPrefs()
        val caps = PushCaps(draws = true, clears = true)
        val all: List<suspend () -> Any?> = listOf(
            { api.join(JoinCode("https://fleet.example.lan:3470", code = "0123456789abcdef0123456789abcdef")) },
            { api.snapshot() },
            { api.events().collect {} },
            { api.transcript("s1", after = 10).collect {} },
            { api.transcriptPage("s1", before = 10, agent = "a1", limit = 50) },
            { api.files("s1", "main") },
            { api.fileAt("mini-1", "/Users/me/src/app/README.md", "s1", offset = 0, len = 10) },
            { api.dispatch("app", "fix login", "Fix it", "mini-1", "web", listOf(image), "claude", model = "sonnet", effort = "low") },
            { api.dispatch("", "try it", "Try it", folder = true) },
            { api.stop("s1") },
            { api.remove("s1") },
            { api.pin("s1", true) },
            { api.setAutomated("s1", true) },
            { api.dismissFlag("s1", 1_796_073_776_760) },
            { api.seeNews("s1", 1_796_073_776_760_000) },
            { api.answerBegun("s1", "t1") },
            { api.rename("s1", "new name") },
            // An answer to a dialog takes no pictures.
            { api.reply("s1", "look", listOf(image), "send-0", 5) },
            { api.reply("s1", "SQLite", sendId = "send-1", dialog = "t1", answers = listOf(DialogAnswer("Which store?", listOf("SQLite"), "the file")), shown = listOf(shown)) },
            { api.reply("s1", "yes", sendId = "send-2", answers = listOf(DialogAnswer("Shall I merge it?", listOf("yes"))), after = After("u1", "Shall I merge it?")) },
            { api.lastMessage("s1") },
            { api.peek("s1") },
            { api.prompts("s1") },
            { api.answerPrompt("s1", "p1", "d1", allow = false, words = "not that folder") },
            { api.answerPrompt("s1", "p1", "d1", allow = true) },
            { api.setModel("s1", "sonnet", "low") },
            { api.rewindPoints("s1") },
            { api.rewind("s1", RewindRequest("0b1c0000-0000-4000-8000-000000000003", RewindMode.Both, force = true, dryRun = true)) },
            { api.move("s1", "mini-2", force = true) },
            { api.abortMove("m1") },
            { api.createUpload("s1", "clip.mp4", 5, "0".repeat(64), "video/mp4") },
            { api.putUploadChunk("u1", 0, ByteArray(5)) },
            { api.uploadStatus("u1") },
            { api.finishUpload("u1") },
            { api.deleteUpload("u1") },
            { api.tunnelGrant("mini-1", 3000, "s1", anyPort = true) },
            { api.weights() },
            { api.setWeight("app", "heavy") },
            { api.setWeight("app", 2.5) },
            { api.setWeight("app", null as String?) },
            { api.appOffer() },
            { api.appPart("1.71.0", 0, 10) },
            { api.pushConfig() },
            { api.pushRegister("token-1", "android", prefs, caps) },
            { api.pushPrefs("token-1", prefs, caps) },
            { api.pushUnregister("token-1") },
            { api.inUse("view-1", true) },
        )
        all.forEach { runCatching { it() } }
    }

    /** What is said of the assistants, from the screens' own code, as it builds these bodies itself. */
    private fun kotlinx.coroutines.test.TestScope.lists(api: FleetApi, sent: Set<JsonObject>) {
        val list = parseList(File(fixtures, "list.json").readText())
        val q = list.questions.first()
        val state = MutableStateFlow(SessionsState(Snapshot(serverCapabilities = listOf(ServerCapability.LISTS)), Link.Live))
        val now = { testScheduler.currentTime }
        val lists = Lists(state, backgroundScope, now) { api }.also { it.watch(list = true) }
        val ups = SetUps(lists, DraftStore(testDriver(), backgroundScope), backgroundScope, now) { api }
        val checked = parseChecked(File(fixtures, "assistant_check.json").readText())
        lists.reload()
        runCurrent()
        val page = settingUp(lists.state.value.lists, null).single().setUp.page!!
        val calls: List<suspend () -> Any?> = listOf(
            { api.answerQuestion(list.id, q.question.id, q.shown, 1, null) },
            { api.answerQuestion(list.id, q.question.id, q.shown, null, "neither") },
            { api.tellAssistant(list.id, "And the footer", "send-3", "R1") },
            { ups.check("example/app", "claude", "mini-1") },
        )
        calls.forEach { c -> launchNow { runCatching { c() } } }
        ups.begin("example/app", checked.copy(missing = emptyList(), machine = "mini-1"), keep = true)
        runCurrent()
        ups.saw("l1", page)
        ups.reads("l1", page)
        ups.set("l1", page.picks[0], page.picks[0].area.offered.last())
        ups.approve("l1", page)
        runCurrent()
        ups.type("l1", "We release on Fridays")
        ups.wrong("l1")
        runCurrent()
        ups.stop("l1")
        runCurrent()
        // Another assistant's, which failed to start.
        val failed = File(fixtures, "list_setup.json").readText().replace("\"state\": \"ready\"", "\"state\": \"failed\"")
        ups.again(settingUp(listOf(parseList(failed)), null).single())
        runCurrent()
        Turns(lists, backgroundScope) { api }.turn(TurnBox("l1", "shop", paused = false, sessions = 0, atWork = 0), Turn.Pause)
        runCurrent()
        assertEquals(4, sent.count { it["path"].toString().let { p -> "/setup/" in p || p == "\"/lists/l1\"" && "body" in it } }, "the screens sent less than expected")
    }

    private fun kotlinx.coroutines.test.TestScope.launchNow(block: suspend () -> Unit) {
        backgroundScope.launch(UnconfinedTestDispatcher(testScheduler)) { block() }
        runCurrent()
    }

    private fun write(sent: List<JsonObject>) {
        // An id made anew each time.
        val uuid = Regex("[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}")
        val text = Json { prettyPrint = true; prettyPrintIndent = "  " }.encodeToString(JsonArray.serializer(), JsonArray(sent))
            .replace(Regex("\"send_id\": \"${uuid.pattern}\""), "\"send_id\": \"send-4\"") + "\n"
        val file = File(fixtures, "sent/requests.json")
        if (System.getenv("UPDATE_MOBILE_FIXTURES") != null) {
            file.parentFile.mkdirs()
            file.writeText(text)
        }
        assertEquals(
            file.takeIf { it.exists() }?.readText(),
            text,
            "the app sends something else: UPDATE_MOBILE_FIXTURES=1 ./gradlew :core:testAndroidHostTest --rerun",
        )
    }
}
