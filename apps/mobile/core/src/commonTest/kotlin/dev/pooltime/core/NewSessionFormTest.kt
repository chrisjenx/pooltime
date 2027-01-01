package dev.pooltime.core

import dev.pooltime.core.drafts.Draft
import dev.pooltime.core.drafts.DraftImage
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.Repo
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.ProfileFilterStore
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.sessions.NewSessionRequest
import dev.pooltime.core.sessions.Targets
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryFileCache
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.store.Preferences
import dev.pooltime.core.vm.NewSessionViewModel
import io.ktor.client.engine.mock.respond
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpStatusCode
import io.ktor.http.content.OutgoingContent
import io.ktor.http.headersOf
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue

/** What the New session form sends is what it shows. */
@OptIn(ExperimentalCoroutinesApi::class)
class NewSessionFormTest {
    @AfterTest
    fun tearDown() = Dispatchers.resetMain()

    private fun machine(name: String, vararg repos: String) =
        MachineInfo(name = name, online = true, capabilities = listOf(Capability.DISPATCH), repos = repos.map { Repo(it, "/home/user/$it") })

    private val fleet = Snapshot(machines = listOf(machine("mini-1", "shop", "site"), machine("mini-2", "tools")))
    private val sent = ArrayList<JsonObject>()
    private lateinit var drafts: DraftStore

    private fun TestScope.form(): NewSessionViewModel {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val engine = testEngine(testScheduler) { req ->
            if (req.url.encodedPath.endsWith("/dispatch")) sent += Json.parseToJsonElement((req.body as OutgoingContent.ByteArrayContent).bytes().decodeToString()).jsonObject
            respond("""{"machine":"mini-1","result":{"ok":true}}""", HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "application/json"))
        }
        val creds = CredentialStore(MemoryStore()).apply { save(Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_a", "phone", "admin")) }
        val conn = ConnectionRepository(creds) { s, _, t -> FleetApi(engine, s, t) }
        val cache = MemoryFileCache().apply { write("snapshot.json", FleetJson.encodeToString(Snapshot.serializer(), fleet)) }
        if (!::drafts.isInitialized) drafts = DraftStore(testDriver(), backgroundScope)
        return NewSessionViewModel(SessionsRepository(conn, backgroundScope, cache = cache), drafts, ProfileFilterStore(Preferences(MemoryStore()), conn.credentials)).also { runCurrent() }
    }

    /** A list, code or a log in the prompt came to Claude as one long line. */
    @Test
    fun aPromptKeepsItsLines() {
        val t = Targets.of(fleet)
        fun prompt(s: String) = NewSessionRequest.parse(s, t).prompt
        assertEquals("fix these:\n- the lamp page\n\n    indented  code", prompt("fix these:\n- the lamp page\n\n    indented  code\n"))
        // Where it runs is taken out with the gap it leaves, and no more.
        assertEquals("fix these:\n- a\n  b", prompt("@shop fix these:\n- a\n  b"))
        assertEquals("fix these:\n- a", prompt("@mini-1 @shop\nfix these:\n- a"))
        assertEquals("look at it\n  then go on", prompt("look @shop at it\n  then go on"))
        assertEquals("first\nlast", prompt("first\n@mini-1\nlast"))
        assertEquals("go", prompt("go @shop"))
        assertEquals("", prompt("@shop"))
        assertEquals("fix these: - a", NewSessionRequest.parse("@shop fix these:\n- a", t).name())
    }

    /** The image of a deleted tag went along unseen, even days later with another prompt. */
    @Test
    fun anImageWhoseTagWasDeletedIsNotSent() = runTest {
        val vm = form()
        vm.addImage("jpg", "AAAA")
        vm.addImage("jpg", "BBBB")
        vm.setRepo("shop")
        vm.setPrompt("compare with [Image #2]")
        vm.start()
        runCurrent()
        assertEquals(listOf("2"), sent.single()["images"]!!.jsonArray.map { it.jsonObject["id"]!!.jsonPrimitive.content })
        vm.addImage("jpg", "CCCC")
        vm.setPrompt("")
        drafts.flush()
        assertTrue(drafts.load(DraftKeys.NEW_SESSION).isEmpty)
    }

    /** Shared into the form while it is open: it was not shown, and the next key typed overwrote it. */
    @Test
    fun whatIsSharedIntoTheOpenFormIsThere() = runTest {
        val vm = form()
        vm.setPrompt("Look at this")
        drafts.replace(DraftKeys.NEW_SESSION, drafts.load(DraftKeys.NEW_SESSION).withShared(Shared("https://example.com/lamp", listOf(DraftImage(1, "image/jpeg", "AAAA"))), session = true))
        runCurrent()
        assertEquals("Look at this\nhttps://example.com/lamp [Image #1] ", vm.ui.value.prompt)
        assertEquals(1, vm.ui.value.images.size)
        // Another composer's is none of its business.
        drafts.replace(DraftKeys.chat("c"), Draft("hello"))
        runCurrent()
        assertTrue(vm.ui.value.prompt.startsWith("Look at this"))
    }

    /** Shared while the form says "Starting…": it went with the form when that was done. */
    @Test
    fun whatIsSharedWhileItStartsWaitsForTheNextOne() = runTest {
        val vm = form()
        vm.addImage("jpg", "AAAA")
        vm.setRepo("shop")
        // A phone's keyboard leaves a space.
        vm.setPrompt("Look at [Image #1] then ")
        vm.start()
        drafts.replace(DraftKeys.NEW_SESSION, drafts.load(DraftKeys.NEW_SESSION).withShared(Shared("https://example.com/lamp", listOf(DraftImage(1, "image/jpeg", "BBBB"))), session = true))
        runCurrent()
        assertEquals(1, sent.size)
        assertEquals("https://example.com/lamp [Image #2]", vm.ui.value.prompt)
        assertEquals(listOf("BBBB"), vm.ui.value.images.map { it.data })
        assertEquals("https://example.com/lamp [Image #2]", drafts.load(DraftKeys.NEW_SESSION).text)
    }
}
