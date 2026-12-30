package dev.pooltime.core

import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.Repo
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.proto.effectiveLocation
import dev.pooltime.core.sessions.NewSessionRequest
import dev.pooltime.core.sessions.Targets
import dev.pooltime.core.sessions.defaultLocation
import dev.pooltime.core.sessions.locationChoices
import dev.pooltime.core.sessions.pickRepo
import dev.pooltime.core.sessions.repoChoices
import kotlin.test.Test
import kotlin.test.assertEquals

class LocationTargetsTest {
    private fun machine(name: String, location: String?, vararg repos: String) =
        MachineInfo(name = name, online = true, location = location, repos = repos.map { Repo(it, "/Users/me/$it") })

    private val fleet = Snapshot(
        machines = listOf(
            machine("laptop", "local", "app"),
            machine("mini-1", null, "app", "tools"),
        ),
    )

    @Test
    fun parsesRemoteAndLocal() {
        val t = Targets.of(fleet)
        val r = NewSessionRequest.parse("@remote fix it", t)
        assertEquals("@remote", r.machine)
        assertEquals("fix it", r.prompt)
        val l = NewSessionRequest.parse("fix @app on @LOCAL", t)
        assertEquals("@local", l.machine)
        assertEquals("app", l.repo)
        assertEquals("fix on", l.prompt)
        // One target only: a second stays in the prompt.
        val both = NewSessionRequest.parse("@remote @mini-1 go", t)
        assertEquals("@remote", both.machine)
        assertEquals("@mini-1 go", both.prompt)
        // A location picks among its machines' repos.
        assertEquals("app" to null, pickRepo(NewSessionRequest.parse("@local go", t), fleet).getOrThrow())
        assertEquals(listOf("app", "tools"), repoChoices(fleet, "@remote").map { it.target })
        assertEquals(listOf("app"), repoChoices(fleet, "@local").map { it.target })
    }

    @Test
    fun machineNamedRemoteOnlyWithoutTags() {
        var s = Snapshot(machines = listOf(machine("remote", null, "app"), machine("laptop", null, "app")))
        val named = NewSessionRequest.parse("@remote go", Targets.of(s))
        assertEquals("remote", named.machine)
        // Once a machine is tagged remote, the word is the location.
        s = s.copy(machines = listOf(s.machines[0], s.machines[1].copy(location = "remote")))
        assertEquals("@remote", NewSessionRequest.parse("@remote go", Targets.of(s)).machine)
        // A machine named after a location is still reachable by name through the other word's tag.
        s = Snapshot(machines = listOf(machine("local", null, "app"), machine("mini-1", "local", "app")))
        assertEquals("@local", NewSessionRequest.parse("@local go", Targets.of(s)).machine)
        assertEquals("local", NewSessionRequest.parse("@local go", Targets.of(Snapshot(machines = listOf(machine("local", null, "app"))))).machine)
    }

    @Test
    fun untaggedAndUnknownLocationsAreRemote() {
        assertEquals("remote", machine("a", null).effectiveLocation)
        assertEquals("remote", machine("a", "elsewhere").effectiveLocation)
        assertEquals("local", machine("a", "local").effectiveLocation)
    }

    @Test
    fun theDefaultIsALocationOnlyInAFleetWithBoth() {
        assertEquals("remote", defaultLocation(fleet.copy(startOn = "remote")))
        assertEquals("local", defaultLocation(fleet.copy(startOn = "local")))
        // Offline ones count: the session then starts on another machine.
        val asleep = fleet.copy(startOn = "remote", machines = listOf(fleet.machines[0], fleet.machines[1].copy(online = false)))
        assertEquals("remote", defaultLocation(asleep))
        // `any`, an older server, a value this app doesn't know, and a fleet all at one place.
        for (on in listOf("any", null, "moon")) assertEquals(null, defaultLocation(fleet.copy(startOn = on)))
        assertEquals(null, defaultLocation(Snapshot(machines = listOf(machine("mini-1", null, "app")), startOn = "remote")))
    }

    @Test
    fun locationsAreOfferedOnlyWhenMachinesSitAtBoth() {
        assertEquals(listOf("remote", "local"), locationChoices(fleet))
        val offline = fleet.copy(machines = listOf(fleet.machines[0].copy(online = false), fleet.machines[1]))
        assertEquals(emptyList(), locationChoices(offline))
    }
}
