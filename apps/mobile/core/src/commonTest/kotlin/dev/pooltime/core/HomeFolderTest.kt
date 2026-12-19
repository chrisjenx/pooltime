package dev.pooltime.core

import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.Repo
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.ProfileFilterStore
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.sessions.NO_PROJECT
import dev.pooltime.core.sessions.NewSessionRequest
import dev.pooltime.core.sessions.Targets
import dev.pooltime.core.sessions.pickRepo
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
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/**
 * Sessions with no project: `@home` / `@~` in the prompt or "No project" in the repo picker start
 * a session in a new folder of its own, on a machine whose agent lists [Capability.HOME_FOLDER].
 */
@OptIn(ExperimentalCoroutinesApi::class)
class HomeFolderTest {
    @AfterTest
    fun tearDown() = Dispatchers.resetMain()

    private fun machine(name: String, vararg repos: String, home: Boolean = false, online: Boolean = true) = MachineInfo(
        name = name,
        online = online,
        capabilities = listOf(Capability.DISPATCH) + if (home) listOf(Capability.HOME_FOLDER) else emptyList(),
        repos = repos.map { Repo(it, "/Users/me/src/$it") },
    )

    private val fleet = Snapshot(
        machines = listOf(
            machine("mini-1", "app", "tools", home = true),
            machine("mini-2", "app"),
            machine("mini-3", "app", home = true, online = false),
        ),
        serverCapabilities = listOf(ServerCapability.HOME_FOLDER),
    )

    @Test
    fun atHomeAndAtTildeMeanNoProject() {
        val t = Targets.of(fleet)
        val r = NewSessionRequest.parse("@home write a script", t)
        assertTrue(r.folder)
        assertNull(r.repo)
        assertNull(r.machine)
        assertEquals("write a script", r.prompt)
        assertEquals("write a script", r.name())
        assertTrue(NewSessionRequest.parse("go @~", t).folder)
        assertEquals("go", NewSessionRequest.parse("go @~", t).prompt)
        assertTrue(NewSessionRequest.parse("@HOME go", t).folder)
        // A machine still goes with it.
        val on = NewSessionRequest.parse("@mini-1 @home go", t)
        assertEquals("mini-1", on.machine)
        assertTrue(on.folder)
        // Only the first counts: another stays in the prompt.
        assertEquals("go @~", NewSessionRequest.parse("@home go @~", t).prompt)
        // Without it there is no folder.
        assertFalse(NewSessionRequest.parse("@app go", t).folder)
    }

    @Test
    fun aMachineOrRepoNamedHomeWins() {
        val m = Snapshot(machines = listOf(machine("home", "app", home = true)))
        val r = NewSessionRequest.parse("@home go", Targets.of(m))
        assertEquals("home", r.machine)
        assertFalse(r.folder)
        // `@~` has no such clash.
        assertTrue(NewSessionRequest.parse("@~ go", Targets.of(m)).folder)
        val repo = Snapshot(machines = listOf(machine("mini-1", "home", home = true)))
        val rr = NewSessionRequest.parse("@home go", Targets.of(repo))
        assertEquals("home", rr.repo)
        assertFalse(rr.folder)
    }

    @Test
    fun aFolderRequestIgnoresTheRepo() {
        val r = NewSessionRequest.parse("@home @app/api go", Targets.of(fleet))
        assertTrue(r.folder)
        assertEquals("" to null, pickRepo(r, fleet).getOrThrow())
        assertEquals("" to null, pickRepo(NewSessionRequest(folder = true, repo = "app", subdir = "x"), fleet).getOrThrow())
    }

    @Test
    fun manyReposMentionTheNoProjectOption() {
        val e = pickRepo(NewSessionRequest(prompt = "x"), fleet).exceptionOrNull()!!
        assertEquals("pick a repo (or @home for a new folder): app, tools", e.message)
    }

    private fun TestScope.newSessionVm(snap: Snapshot): NewSessionViewModel {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val conn = ConnectionRepository(CredentialStore(MemoryStore())) { _, _, _ -> error("no network in tests") }
        val cache = MemoryFileCache().apply { write("snapshot.json", FleetJson.encodeToString(Snapshot.serializer(), snap)) }
        val repo = SessionsRepository(conn, backgroundScope, cache = cache)
        val store = ProfileFilterStore(Preferences(MemoryStore()), MutableStateFlow(null))
        return NewSessionViewModel(repo, DraftStore(testDriver(), backgroundScope), store).also { runCurrent() }
    }

    @Test
    fun noProjectIsOfferedOnlyWhereAMachineCanStartOne() = runTest {
        val vm = newSessionVm(fleet)
        assertTrue(vm.ui.value.noProject)
        vm.setMachine("mini-2")
        runCurrent()
        assertFalse(vm.ui.value.noProject)
        // An offline machine that could does not count.
        vm.setMachine("mini-3")
        runCurrent()
        assertFalse(vm.ui.value.noProject)
        vm.setMachine("mini-1")
        runCurrent()
        assertTrue(vm.ui.value.noProject)
        val old = newSessionVm(Snapshot(machines = listOf(machine("mini-2", "app"))))
        assertFalse(old.ui.value.noProject)
    }

    @Test
    fun pickingNoProjectResolvesToAFolder() = runTest {
        val vm = newSessionVm(fleet)
        vm.setPrompt("sketch a script")
        vm.setSubdir("api")
        vm.setRepo(NO_PROJECT)
        runCurrent()
        assertTrue(vm.ui.value.folder)
        val r = vm.resolve().getOrThrow()
        assertTrue(r.folder)
        assertEquals("", r.repo)
        assertNull(r.subdir)
        assertNull(r.machine)
        // `@repo` in the prompt wins over the picker.
        vm.setPrompt("@app sketch a script")
        val withRepo = vm.resolve().getOrThrow()
        assertFalse(withRepo.folder)
        assertEquals("app", withRepo.repo)
        // A repo picked again clears it.
        vm.setRepo("tools")
        runCurrent()
        assertFalse(vm.ui.value.folder)
    }

    @Test
    fun atHomeInThePromptWinsOverAPickedRepo() = runTest {
        val vm = newSessionVm(fleet)
        vm.setRepo("app")
        vm.setSubdir("api")
        vm.setPrompt("@home sketch a script")
        val r = vm.resolve().getOrThrow()
        assertTrue(r.folder)
        assertEquals("", r.repo)
        assertNull(r.subdir)
        assertEquals("sketch a script", r.prompt)
    }

    @Test
    fun aFolderNeedsAMachineThatCanStartOne() = runTest {
        val vm = newSessionVm(fleet)
        vm.setPrompt("@mini-2 @home go")
        assertEquals("mini-2 can't start a session without a project (update its pooltime)", vm.resolve().exceptionOrNull()?.message)
        vm.setPrompt("go")
        vm.setRepo(NO_PROJECT)
        vm.setMachine("mini-2")
        assertEquals("mini-2 can't start a session without a project (update its pooltime)", vm.resolve().exceptionOrNull()?.message)
        val none = newSessionVm(
            fleet.copy(machines = listOf(machine("mini-2", "app"), machine("mini-3", "app", home = true, online = false))),
        )
        none.setPrompt("@~ go")
        assertEquals("no online machine can start a session without a project", none.resolve().exceptionOrNull()?.message)
    }

    @Test
    fun anOlderServerIsNamedAsTheReasonNotThePlacement() = runTest {
        // The machines can, but the server would drop `folder` and fail to place the session.
        val vm = newSessionVm(fleet.copy(serverCapabilities = emptyList()))
        vm.setPrompt("@mini-1 @home go")
        val e = vm.resolve().exceptionOrNull()
        assertEquals("the fleet server is too old for no-project sessions (update its pooltime)", e?.message)
        vm.setPrompt("go")
        vm.setRepo(NO_PROJECT)
        assertEquals("the fleet server is too old for no-project sessions (update its pooltime)", vm.resolve().exceptionOrNull()?.message)
    }

    @Test
    fun startSendsFolderAndAnEmptyRepo() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val sent = ArrayList<String>()
        val engine = testEngine(testScheduler) { req ->
            if (req.url.encodedPath.endsWith("/dispatch")) sent += (req.body as OutgoingContent.ByteArrayContent).bytes().decodeToString()
            respond("""{"machine":"mini-1","result":{"ok":true}}""", HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "application/json"))
        }
        val creds = CredentialStore(MemoryStore()).apply { save(Credentials("https://fleet.example.lan:3470", "ab".repeat(32), "ptf_a", "phone", "admin")) }
        val conn = ConnectionRepository(creds) { s, _, t -> FleetApi(engine, s, t) }
        val cache = MemoryFileCache().apply { write("snapshot.json", FleetJson.encodeToString(Snapshot.serializer(), fleet)) }
        val repo = SessionsRepository(conn, backgroundScope, cache = cache)
        val vm = NewSessionViewModel(repo, DraftStore(testDriver(), backgroundScope), ProfileFilterStore(Preferences(MemoryStore()), conn.credentials))
        runCurrent()
        vm.setPrompt("@home sketch a script")
        vm.start()
        runCurrent()
        val body = Json.parseToJsonElement(sent.single()).jsonObject
        assertEquals("true", body["folder"]?.jsonPrimitive?.content)
        assertEquals("", body["repo"]?.jsonPrimitive?.content)
        assertFalse("subdir" in body)
    }
}
