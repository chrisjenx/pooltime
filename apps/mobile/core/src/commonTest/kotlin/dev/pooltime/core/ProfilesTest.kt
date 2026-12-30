package dev.pooltime.core

import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.fixtures.Fixtures
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.ProfileInfo
import dev.pooltime.core.proto.Repo
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.proto.UpdateProblem
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.ProfileFilterStore
import dev.pooltime.core.repo.UpdateNoticeStore
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.sessions.DispatchTarget
import dev.pooltime.core.sessions.ProfileCount
import dev.pooltime.core.sessions.ProfileFilter
import dev.pooltime.core.sessions.cycleFilter
import dev.pooltime.core.sessions.dispatchTarget
import dev.pooltime.core.sessions.profileCounts
import dev.pooltime.core.sessions.profileOptions
import dev.pooltime.core.sessions.quickSwitchFilter
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.MemoryFileCache
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.store.Preferences
import dev.pooltime.core.vm.NewSessionViewModel
import dev.pooltime.core.vm.SessionsViewModel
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
 * Claude Code profiles in the session list: the filter, its counts, the remembered choice and the
 * profile a new session is sent to. Sessions from older agents carry no profile: they show under
 * every filter and count in every profile, and never add a profile of their own.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class ProfilesTest {
    private val fleetA = Credentials("https://fleet-a.example.lan:3470", "ab".repeat(32), "ptf_a", "phone", "admin")
    private val fleetB = Credentials("https://fleet-b.example.lan:3470", "cd".repeat(32), "ptf_b", "phone", "admin")

    @AfterTest
    fun tearDown() = Dispatchers.resetMain()

    private val personal = ProfileInfo(id = "claude-personal", label = "Personal", default = true)
    private val work = ProfileInfo(id = "claude-work", label = "Work")

    private val laptop = MachineInfo(
        name = "laptop",
        online = true,
        capabilities = listOf(Capability.DISPATCH, Capability.PROFILES),
        repos = listOf(Repo("app", "/home/user/src/app")),
        profiles = listOf(personal, work),
    )

    /** An older agent: no profiles capability, no profiles, sessions without a profile. */
    private val oldBox = MachineInfo(
        name = "old-box",
        online = true,
        capabilities = listOf(Capability.DISPATCH),
        repos = listOf(Repo("app", "/home/user/app")),
    )

    private fun session(id: String, state: SessionState, profile: ProfileInfo?, machine: String = "laptop") = FleetSession(
        machine = machine,
        sessionId = id,
        name = id,
        state = state,
        status = if (state == SessionState.Working) SessionStatus.Busy else null,
        profile = profile?.id,
        profileLabel = profile?.label,
    )

    private val twoProfiles = Snapshot(
        serverCapabilities = listOf(Capability.PROFILES),
        machines = listOf(laptop, oldBox),
        sessions = listOf(
            session("p1", SessionState.Blocked, personal),
            session("p2", SessionState.Working, personal),
            session("w1", SessionState.Blocked, work),
            session("w2", SessionState.Working, work),
            session("w3", SessionState.Working, work),
            session("o1", SessionState.Blocked, null, machine = "old-box"),
        ),
    )

    private fun TestScope.sessionsVm(snap: Snapshot, store: ProfileFilterStore = ProfileFilterStore(Preferences(MemoryStore()), MutableStateFlow(fleetA))): SessionsViewModel {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val cache = MemoryFileCache().apply { write("snapshot.json", FleetJson.encodeToString(Snapshot.serializer(), snap)) }
        // Not joined: the list is the cached snapshot and the stream never starts.
        val conn = ConnectionRepository(CredentialStore(MemoryStore())) { _, _, _ -> error("no network in tests") }
        return SessionsViewModel(SessionsRepository(conn, backgroundScope, cache = cache), store, UpdateNoticeStore(Preferences(MemoryStore()))).also { runCurrent() }
    }

    private fun SessionsViewModel.shownIds() = ui.value.sections.flatMap { sec -> sec.sessions.map { it.sessionId } }.toSet()

    @Test
    fun a_failed_update_shows_until_dismissed() = runTest {
        val p = UpdateProblem(machine = "mini-2", version = "1.71.0", title = "mini-2: update to 1.71.0 failed")
        val vm = sessionsVm(twoProfiles.copy(updateProblem = p))
        assertEquals(p, vm.ui.value.updateProblem)
        vm.dismissUpdate(p)
        runCurrent()
        assertEquals(null, vm.ui.value.updateProblem)
        // Dismissing one that differs (it went offline, another version) leaves this one to show.
        vm.dismissUpdate(p.copy(offline = true))
        runCurrent()
        assertEquals(p, vm.ui.value.updateProblem)
    }

    @Test
    fun filter_shows_only_that_profile_plus_profileless() = runTest {
        val vm = sessionsVm(twoProfiles)
        assertEquals(ProfileFilter.All, vm.ui.value.filter)
        assertEquals(setOf("p1", "p2", "w1", "w2", "w3", "o1"), vm.shownIds())

        vm.setFilter(ProfileFilter.Only("claude-personal"))
        runCurrent()
        assertEquals(ProfileFilter.Only("claude-personal"), vm.ui.value.filter)
        assertEquals(setOf("p1", "p2", "o1"), vm.shownIds())
        // The counts above the list are the filter's.
        assertEquals(2, vm.ui.value.counts.blocked)
        assertEquals(1, vm.ui.value.counts.working)

        vm.setFilter(ProfileFilter.Only("claude-work"))
        runCurrent()
        assertEquals(setOf("w1", "w2", "w3", "o1"), vm.shownIds())

        vm.setFilter(ProfileFilter.All)
        runCurrent()
        assertEquals(6, vm.shownIds().size)
    }

    @Test
    fun badge_counts_every_profile() = runTest {
        val vm = sessionsVm(twoProfiles)
        vm.setFilter(ProfileFilter.Only("claude-personal"))
        runCurrent()
        // p1, w1 and the old agent's o1 wait, whatever the filter shows.
        assertEquals(3, vm.needYouBadge.value)
        vm.setFilter(ProfileFilter.Only("claude-work"))
        runCurrent()
        assertEquals(3, vm.needYouBadge.value)
    }

    @Test
    fun automated_sessions_are_in_no_count_and_start_folded_but_a_search_opens_them() = runTest {
        val tagged = twoProfiles.copy(sessions = twoProfiles.sessions.map { it.copy(automated = dev.pooltime.core.proto.Automated()) })
        assertEquals(listOf(0 to 0, 0 to 0), profileCounts(tagged).map { it.needYou to it.working })
        val vm = sessionsVm(tagged)
        assertEquals(0, vm.needYouBadge.value)
        val key = "group:Automated"
        assertEquals(listOf(key), vm.ui.value.sections.map { it.key })
        assertTrue(key in vm.ui.value.collapsed)
        vm.setQuery("s:working")
        runCurrent()
        assertTrue(key !in vm.ui.value.collapsed)
        vm.setQuery("")
        runCurrent()
        assertTrue(key in vm.ui.value.collapsed)
    }

    @Test
    fun counts_per_profile() = runTest {
        // The old agent's waiting session shows under both filters, so both count it.
        assertEquals(
            listOf(ProfileCount("claude-personal", "Personal", needYou = 2, working = 1), ProfileCount("claude-work", "Work", needYou = 2, working = 2)),
            profileCounts(twoProfiles),
        )
        // A profile with no sessions yet is listed from the machine's report.
        val quiet = twoProfiles.copy(sessions = twoProfiles.sessions.filter { it.profile != "claude-work" })
        assertEquals(ProfileCount("claude-work", "Work", needYou = 1, working = 0), profileCounts(quiet)[1])
        // Behind an old server (no machine profiles) the list comes from the sessions alone.
        val oldServer = twoProfiles.copy(machines = twoProfiles.machines.map { it.copy(profiles = emptyList()) })
        assertEquals(listOf("Personal", "Work"), profileCounts(oldServer).map { it.label })
        // Only older agents: no profiles at all.
        val old = Snapshot(listOf(oldBox), listOf(session("o1", SessionState.Blocked, null, "old-box")))
        assertEquals(emptyList(), profileCounts(old))
        // The VM offers the same.
        val vm = sessionsVm(twoProfiles)
        assertEquals(profileCounts(twoProfiles), vm.ui.value.profiles)
    }

    @Test
    fun choice_is_remembered_per_fleet() = runTest {
        val prefs = Preferences(MemoryStore())
        val fleet = MutableStateFlow<Credentials?>(fleetA)
        val store = ProfileFilterStore(prefs, fleet)
        val vm = sessionsVm(twoProfiles, store)
        vm.setFilter(ProfileFilter.Only("claude-work"))
        runCurrent()

        // The app starts again on the same fleet: the choice is still there.
        val again = ProfileFilterStore(prefs, MutableStateFlow(fleetA))
        assertEquals(ProfileFilter.Only("claude-work"), again.current())
        assertEquals(ProfileFilter.Only("claude-work"), sessionsVm(twoProfiles, again).ui.value.filter)

        // Another fleet has its own (All until picked), and switching back restores the first.
        fleet.value = fleetB
        runCurrent()
        assertEquals(ProfileFilter.All, store.current())
        assertEquals(ProfileFilter.All, vm.ui.value.filter)
        store.set(ProfileFilter.Only("claude-personal"))
        fleet.value = fleetA
        runCurrent()
        assertEquals(ProfileFilter.Only("claude-work"), vm.ui.value.filter)

        // Leaving a fleet forgets its choice.
        store.forget()
        assertEquals(ProfileFilter.All, ProfileFilterStore(prefs, MutableStateFlow(fleetA)).current())
        assertEquals(ProfileFilter.Only("claude-personal"), ProfileFilterStore(prefs, MutableStateFlow(fleetB)).current())
    }

    @Test
    fun switcher_hidden_with_one_profile() = runTest {
        val onePersonal = Snapshot(
            machines = listOf(laptop.copy(profiles = listOf(personal)), oldBox),
            sessions = listOf(session("p1", SessionState.Blocked, personal), session("o1", SessionState.Working, null, "old-box")),
        )
        val store = ProfileFilterStore(Preferences(MemoryStore()), MutableStateFlow(fleetA))
        // A choice remembered from when there were two profiles no longer narrows the list.
        store.set(ProfileFilter.Only("claude-work"))
        val vm = sessionsVm(onePersonal, store)
        assertFalse(vm.ui.value.showSwitcher)
        assertFalse(vm.ui.value.tagRows)
        assertEquals(ProfileFilter.All, vm.ui.value.filter)
        assertEquals(setOf("p1", "o1"), vm.shownIds())

        // None at all (older agents only).
        val none = sessionsVm(Snapshot(listOf(oldBox), listOf(session("o1", SessionState.Working, null, "old-box"))))
        assertFalse(none.ui.value.showSwitcher)
        assertEquals(emptyList(), none.ui.value.profiles)

        // Two: shown, and rows are tagged in All only.
        val two = sessionsVm(twoProfiles)
        assertTrue(two.ui.value.showSwitcher)
        assertTrue(two.ui.value.tagRows)
        two.setFilter(ProfileFilter.Only("claude-work"))
        runCurrent()
        assertTrue(two.ui.value.showSwitcher)
        assertFalse(two.ui.value.tagRows)
    }

    @Test
    fun store_remembers_the_previous_filter() {
        val prefs = Preferences(MemoryStore())
        val fleet = MutableStateFlow<Credentials?>(fleetA)
        val store = ProfileFilterStore(prefs, fleet)
        assertNull(store.previous(), "nothing before the first change")

        store.set(ProfileFilter.Only("claude-work"))
        assertEquals(ProfileFilter.All, store.previous())
        store.set(ProfileFilter.Only("claude-personal"))
        assertEquals(ProfileFilter.Only("claude-work"), store.previous())
        // Setting the one shown again keeps the one before it.
        store.set(ProfileFilter.Only("claude-personal"))
        assertEquals(ProfileFilter.Only("claude-work"), store.previous())

        // Remembered across restarts, per fleet.
        assertEquals(ProfileFilter.Only("claude-work"), ProfileFilterStore(prefs, MutableStateFlow(fleetA)).previous())
        fleet.value = fleetB
        assertNull(store.previous())
        fleet.value = fleetA

        // Leaving the fleet forgets both.
        store.forget()
        assertEquals(ProfileFilter.All, store.current())
        assertNull(store.previous())
    }

    @Test
    fun cycle_goes_all_then_each_profile_then_all() {
        val profiles = profileCounts(twoProfiles)
        val all = ProfileFilter.All
        val personal = ProfileFilter.Only("claude-personal")
        val work = ProfileFilter.Only("claude-work")
        assertEquals(personal, cycleFilter(all, profiles))
        assertEquals(work, cycleFilter(personal, profiles))
        assertEquals(all, cycleFilter(work, profiles))
        // Backwards wraps the other way.
        assertEquals(work, cycleFilter(all, profiles, step = -1))
        assertEquals(all, cycleFilter(personal, profiles, step = -1))
        // A profile the fleet no longer has counts as All.
        assertEquals(personal, cycleFilter(ProfileFilter.Only("gone"), profiles))
    }

    @Test
    fun quick_switch_flips_between_the_last_two() {
        val profiles = profileCounts(twoProfiles)
        val personal = ProfileFilter.Only("claude-personal")
        val work = ProfileFilter.Only("claude-work")
        assertEquals(work, quickSwitchFilter(personal, work, profiles))
        assertEquals(ProfileFilter.All, quickSwitchFilter(work, ProfileFilter.All, profiles))
        // No previous yet (or it is the one shown, or gone): the next along the cycle.
        assertEquals(personal, quickSwitchFilter(ProfileFilter.All, null, profiles))
        assertEquals(work, quickSwitchFilter(personal, personal, profiles))
        assertEquals(ProfileFilter.All, quickSwitchFilter(work, ProfileFilter.Only("gone"), profiles))
    }

    @Test
    fun vm_quick_switch_and_cycle() = runTest {
        val store = ProfileFilterStore(Preferences(MemoryStore()), MutableStateFlow(fleetA))
        val vm = sessionsVm(twoProfiles, store)
        val personal = ProfileFilter.Only("claude-personal")
        val work = ProfileFilter.Only("claude-work")
        // First tap, nothing before: the next profile.
        assertEquals(personal, vm.quickSwitch())
        // Picked from the sheet, then taps flip Personal <-> Work, even before the list catches up.
        vm.setFilter(work)
        assertEquals(personal, vm.quickSwitch())
        assertEquals(work, vm.quickSwitch())
        runCurrent()
        assertEquals(work, vm.ui.value.filter)
        assertEquals(setOf("w1", "w2", "w3", "o1"), vm.shownIds())
        // Swipes walk the cycle either way.
        assertEquals(ProfileFilter.All, vm.cycleProfile(1))
        assertEquals(personal, vm.cycleProfile(1))
        assertEquals(ProfileFilter.All, vm.cycleProfile(-1))

        // One profile: nothing to switch, nothing changes.
        val oneStore = ProfileFilterStore(Preferences(MemoryStore()), MutableStateFlow(fleetA))
        val one = sessionsVm(twoProfiles.copy(machines = listOf(laptop.copy(profiles = listOf(this@ProfilesTest.personal))), sessions = twoProfiles.sessions.filter { it.profile != "claude-work" }), oneStore)
        assertEquals(ProfileFilter.All, one.quickSwitch())
        assertEquals(ProfileFilter.All, one.cycleProfile(1))
        assertNull(oneStore.previous())
    }

    @Test
    fun dispatch_sends_profile_only_when_supported() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val sent = ArrayList<String>()
        val engine = testEngine(testScheduler) { req ->
            if (req.url.encodedPath.endsWith("/dispatch")) sent += (req.body as OutgoingContent.ByteArrayContent).bytes().decodeToString()
            respond("""{"machine":"laptop","result":{"ok":true}}""", HttpStatusCode.OK, headersOf(HttpHeaders.ContentType, "application/json"))
        }
        val creds = CredentialStore(MemoryStore()).apply { save(fleetA) }
        val conn = ConnectionRepository(creds) { s, _, t -> FleetApi(engine, s, t) }
        val cache = MemoryFileCache().apply { write("snapshot.json", FleetJson.encodeToString(Snapshot.serializer(), twoProfiles)) }
        val repo = SessionsRepository(conn, backgroundScope, cache = cache)
        val store = ProfileFilterStore(Preferences(MemoryStore()), conn.credentials)

        fun send(machine: String?, filter: ProfileFilter, pick: String? = null): Map<String, String?> {
            store.set(filter)
            val vm = NewSessionViewModel(repo, DraftStore(testDriver(), backgroundScope), store)
            runCurrent()
            vm.setPrompt("tidy the readme")
            vm.setRepo("app")
            vm.setMachine(machine)
            if (pick != null) vm.setProfile(pick)
            vm.start()
            runCurrent()
            val body = Json.parseToJsonElement(sent.removeLast()).jsonObject
            return mapOf("machine" to body["machine"]?.jsonPrimitive?.content, "profile" to body["profile"]?.jsonPrimitive?.content)
        }

        // The filter's profile goes to a machine that serves profiles…
        assertEquals("claude-work", send("laptop", ProfileFilter.Only("claude-work"))["profile"])
        // …never to one whose agent doesn't (it would start it in its default profile anyway).
        assertNull(send("old-box", ProfileFilter.Only("claude-work"))["profile"])
        // All: the machine's default profile, so nothing is named.
        assertNull(send("laptop", ProfileFilter.All)["profile"])
        // A profile picked in the form wins over the filter.
        assertEquals("claude-personal", send("laptop", ProfileFilter.Only("claude-work"), pick = "claude-personal")["profile"])
        // Placed by the server: a profile only one machine serves goes to that machine.
        assertEquals(mapOf("machine" to "laptop", "profile" to "claude-work"), send(null, ProfileFilter.Only("claude-work")))
        assertEquals(mapOf("machine" to null, "profile" to null), send(null, ProfileFilter.All))
    }

    @Test
    fun dispatch_never_sends_profile_behind_an_old_server() = runTest {
        // An older server drops `profile` from a dispatch: the session would start in the
        // machine's default profile without an error. So no choice is offered and none is named.
        val oldServer = twoProfiles.copy(serverCapabilities = emptyList())
        assertEquals(emptyList(), profileOptions(oldServer, "laptop"))
        assertEquals(emptyList(), profileOptions(oldServer, null))
        assertEquals(DispatchTarget("laptop", null), dispatchTarget(oldServer, "laptop", ProfileFilter.Only("claude-work"), null))
        assertEquals(DispatchTarget("laptop", null), dispatchTarget(oldServer, "laptop", ProfileFilter.All, "claude-work"))
        assertEquals(DispatchTarget(null, null), dispatchTarget(oldServer, null, ProfileFilter.Only("claude-work"), null))
        // The same fleet behind a server that takes profiles names it.
        assertEquals(DispatchTarget("laptop", "claude-work"), dispatchTarget(twoProfiles, "laptop", ProfileFilter.Only("claude-work"), null))
        // The list still filters behind an old server: it works from the sessions' own fields.
        val vm = sessionsVm(oldServer)
        assertTrue(vm.ui.value.showSwitcher)
    }

    @Test
    fun new_session_profile_defaults_to_the_filter_then_the_machine_default() = runTest {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val conn = ConnectionRepository(CredentialStore(MemoryStore())) { _, _, _ -> error("no network in tests") }
        val cache = MemoryFileCache().apply { write("snapshot.json", FleetJson.encodeToString(Snapshot.serializer(), twoProfiles)) }
        val repo = SessionsRepository(conn, backgroundScope, cache = cache)
        val store = ProfileFilterStore(Preferences(MemoryStore()), MutableStateFlow(fleetA))
        val vm = NewSessionViewModel(repo, DraftStore(testDriver(), backgroundScope), store)
        runCurrent()
        vm.setMachine("laptop")
        runCurrent()
        assertEquals(listOf("claude-personal", "claude-work"), vm.ui.value.profiles.map { it.id })
        assertEquals("claude-personal", vm.ui.value.profile)
        store.set(ProfileFilter.Only("claude-work"))
        runCurrent()
        assertEquals("claude-work", vm.ui.value.profile)
        // A machine whose agent serves no profiles offers no choice.
        vm.setMachine("old-box")
        runCurrent()
        assertEquals(emptyList(), vm.ui.value.profiles)
        assertNull(vm.ui.value.profile)
    }

    @Test
    fun profile_fields_parse_from_the_server() {
        val snap = FleetJson.decodeFromString(Snapshot.serializer(), Fixtures.snapshotJson)
        val m = snap.machines[0]
        assertTrue(Capability.PROFILES in m.capabilities)
        assertEquals(listOf("claude-personal" to true, "claude-work" to false), m.profiles.map { it.id to it.default })
        assertEquals("Work", m.profiles[1].label)
        assertTrue(m.profiles[0].pooled && !m.profiles[0].missing)
        val working = snap.sessions.single { it.name == "fix login redirect" }
        assertEquals("claude-personal", working.profile)
        assertEquals("Personal", working.profileLabel)
        assertTrue(working.attachCmd!!.contains("CLAUDE_CONFIG_DIR"))
        // Older agents' sessions carry none.
        assertTrue(snap.sessions.any { it.profile == null })
        assertTrue(snap.machines[1].profiles.isEmpty())
    }
}
