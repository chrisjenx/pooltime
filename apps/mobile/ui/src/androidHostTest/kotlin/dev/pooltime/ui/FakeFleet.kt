package dev.pooltime.ui

import dev.pooltime.core.proto.Activity
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.ProfileInfo
import dev.pooltime.core.proto.Repo
import dev.pooltime.core.repo.ProfileFilterStore
import dev.pooltime.core.repo.UpdateNoticeStore
import kotlinx.coroutines.flow.MutableStateFlow
import dev.pooltime.core.proto.ActivityKind
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.PrInfo
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.FleetApiFactory
import dev.pooltime.core.repo.PaneWidthStore
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.repo.SettingsRepository
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.MemoryFileCache
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.store.Preferences
import dev.pooltime.core.vm.SessionsViewModel
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import org.koin.core.module.Module
import org.koin.core.module.dsl.viewModel
import org.koin.dsl.module

/**
 * A made-up fleet for screenshots and layout checks: placeholder machines and folders, a mix of
 * states, colours (and none), PRs and long titles. Nothing here touches the network: the sessions
 * come from the device cache the repository reads on start, and the stream is never started.
 */
object FakeFleet {
    private const val MIN = 60_000L

    fun sessions(now: Long = System.currentTimeMillis()): List<FleetSession> = listOf(
        session(
            "a1", "Fix the flaky reconnect test in the sessions repository and tighten the backoff", "blue",
            SessionState.Blocked, now - 2 * MIN, needs = "Approve: run ./gradlew :core:test", machine = "build-box",
        ),
        session(
            "a2", "Rework the onboarding flow so a join code can be pasted as well as scanned", "green",
            SessionState.Working, now - 1 * MIN, status = SessionStatus.Busy, activity = ActivityKind.Active,
            prs = listOf(PrInfo(number = 142, state = "open", checksPending = 2)),
        ),
        session("a3", "Release notes", "purple", SessionState.Working, now - 9 * MIN, status = SessionStatus.Busy, activity = ActivityKind.Active),
        session(
            "a4", "Investigate why the dashboard's usage chart double counts cached tokens on Mondays", "orange",
            SessionState.Working, now - 35 * MIN, status = SessionStatus.Idle, activity = ActivityKind.Idle, machine = "build-box",
            prs = listOf(PrInfo(number = 139, state = "open"), PrInfo(number = 140, state = "merged")),
        ),
        session("a5", "Untitled scratch session for trying out the new markdown renderer", null, SessionState.Working, now - 50 * MIN, status = SessionStatus.Idle, activity = ActivityKind.Idle),
        session("a6", "Bump Compose Multiplatform and fix the deprecations", "yellow", SessionState.Done, now - 3 * 60 * MIN, prs = listOf(PrInfo(number = 131, state = "merged"))),
        session("a7", "Migrate the settings screen to the new spacing scale", "pink", SessionState.Done, now - 5 * 60 * MIN),
        session("a8", "Clean up worktrees", "cyan", SessionState.Done, now - 26 * 60 * MIN, machine = "build-box"),
        session("a9", "Try the red badge", "red", SessionState.Failed, now - 30 * 60 * MIN),
    )

    private fun session(
        id: String,
        name: String,
        color: String?,
        state: SessionState,
        at: Long,
        status: SessionStatus? = null,
        activity: ActivityKind? = null,
        needs: String? = null,
        machine: String = "laptop",
        prs: List<PrInfo> = emptyList(),
    ) = FleetSession(
        machine = machine,
        sessionId = "$id-0000-0000-0000-000000000000",
        name = name,
        cwd = "/home/user/src/app",
        projectDir = "/home/user/src/app",
        project = "app",
        state = state,
        status = status,
        needs = needs,
        waitingFor = if (state == SessionState.Blocked) "permission" else null,
        startedAt = at,
        createdAt = at - 60 * MIN,
        finishedAt = if (state == SessionState.Done || state == SessionState.Failed) at else null,
        color = color,
        prs = prs.map { it.copy(url = "https://example.com/pr/${it.number}", title = "A change") },
        activity = activity?.let { Activity(kind = it, since = at) },
    )

    /**
     * A laptop serving two Claude Code profiles (Personal, the default, and Work) and an older
     * agent whose sessions carry none.
     */
    fun profiles(now: Long = System.currentTimeMillis()): Snapshot {
        val personal = ProfileInfo(id = "claude-personal", label = "Personal", default = true)
        val work = ProfileInfo(id = "claude-work", label = "Work")
        fun FleetSession.inProfile(p: ProfileInfo) = copy(profile = p.id, profileLabel = p.label)
        return Snapshot(
            serverCapabilities = listOf(Capability.PROFILES),
            machines = listOf(
                MachineInfo(
                    name = "laptop",
                    online = true,
                    capabilities = listOf(Capability.DISPATCH, Capability.PROFILES),
                    repos = listOf(Repo("app", "/home/user/src/app")),
                    profiles = listOf(personal, work),
                ),
                MachineInfo(name = "old-box", online = true, capabilities = listOf(Capability.DISPATCH), repos = listOf(Repo("app", "/home/user/app"))),
            ),
            sessions = listOf(
                session("b1", "Plan the trip: book the train and the hotel", "green", SessionState.Blocked, now - 3 * MIN, needs = "Book the 9:10 train? (y/n)").inProfile(personal),
                session("b2", "Sort the photo library by year", "purple", SessionState.Working, now - 6 * MIN, status = SessionStatus.Busy, activity = ActivityKind.Active).inProfile(personal),
                session("b3", "Pack list for the weekend", null, SessionState.Working, now - 20 * MIN, status = SessionStatus.Busy, activity = ActivityKind.Active).inProfile(personal),
                session("c1", "Review the vendor contract and flag the risky clauses", "blue", SessionState.Blocked, now - 1 * MIN, needs = "Approve: read contracts/vendor.pdf").inProfile(work),
                session("c2", "Draft the quarterly update", "orange", SessionState.Working, now - 12 * MIN, status = SessionStatus.Busy, activity = ActivityKind.Active).inProfile(work),
                session("d1", "Old agent: nightly build", "red", SessionState.Blocked, now - 40 * MIN, needs = "Retry the flaky step?", machine = "old-box"),
            ),
        )
    }

    fun snapshot(): Snapshot = Snapshot(
        machines = listOf(MachineInfo(name = "laptop", online = true), MachineInfo(name = "build-box", online = true)),
        sessions = sessions(),
    )

    /** Koin bindings for the real sessions list over [snapshot]. */
    fun module(snapshot: Snapshot = snapshot()): Module = module {
        val store = MemoryStore()
        val prefs = Preferences(store)
        single { prefs }
        single { SettingsRepository(prefs) }
        single { PaneWidthStore(prefs) }
        single { UpdateNoticeStore(prefs) }
        single { ProfileFilterStore(prefs, MutableStateFlow(null)) }
        single {
            val cache = MemoryFileCache().apply { write("snapshot.json", FleetJson.encodeToString(Snapshot.serializer(), snapshot)) }
            val connection = ConnectionRepository(CredentialStore(store), FleetApiFactory { _, _, _ -> error("no network in tests") })
            SessionsRepository(connection, CoroutineScope(SupervisorJob() + Dispatchers.Unconfined), cache = cache)
        }
        viewModel { SessionsViewModel(get(), get(), get()) }
    }
}
