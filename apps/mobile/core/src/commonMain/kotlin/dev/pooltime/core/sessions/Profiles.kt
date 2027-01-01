package dev.pooltime.core.sessions

import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.Snapshot

/**
 * Which Claude Code profile's sessions the list shows. Sessions from older agents carry no profile
 * and show under every filter.
 */
sealed interface ProfileFilter {
    data object All : ProfileFilter
    data class Only(val id: String) : ProfileFilter

    fun matches(s: FleetSession): Boolean = when (this) {
        All -> true
        is Only -> s.profile == null || s.profile == id
    }

    /** Whether what is of profile [id] shows; an empty one is not known. */
    fun matches(id: String): Boolean = this !is Only || id.isEmpty() || this.id == id
}

/** A profile in the switcher, with what its filter would show: waiting and working sessions. */
data class ProfileCount(val id: String, val label: String, val needYou: Int, val working: Int)

/** A profile a new session can start in. */
data class ProfileOption(val id: String, val label: String, val default: Boolean)

private class Seen(val id: String, var label: String?, var default: Boolean)

/** Profiles in display order: default ones first, then by label. */
private fun ordered(seen: Collection<Seen>): List<Seen> =
    seen.sortedWith(compareBy<Seen> { !it.default }.thenBy { (it.label ?: it.id).lowercase() }.thenBy { it.id })

private fun MutableMap<String, Seen>.addMachine(m: MachineInfo) {
    for (p in m.profiles) {
        if (p.id.isEmpty() || p.missing) continue
        val s = getOrPut(p.id) { Seen(p.id, null, false) }
        if (s.label == null) s.label = p.label.ifEmpty { null }
        s.default = s.default || p.default
    }
}

/**
 * The fleet's profiles, each with what its filter would show waiting and working (sessions without
 * a profile count in every one, as they show in every one). The list comes from the machines'
 * reports (labels for profiles with no sessions yet) and the sessions themselves (an older server
 * drops the machines' profiles). A missing profile with no sessions is left out.
 */
fun profileCounts(snap: Snapshot): List<ProfileCount> {
    val seen = LinkedHashMap<String, Seen>()
    snap.machines.forEach { seen.addMachine(it) }
    for (s in snap.sessions) {
        val id = s.profile ?: continue
        val p = seen.getOrPut(id) { Seen(id, null, false) }
        if (p.label == null) p.label = s.profileLabel?.ifEmpty { null }
    }
    return ordered(seen.values).map { p ->
        val f = ProfileFilter.Only(p.id)
        val shown = snap.sessions.filter(f::matches)
        ProfileCount(
            p.id,
            p.label ?: p.id,
            needYou = shown.count { groupOf(it) != Group.Automated && stateGroup(it) == Group.NeedsInput },
            working = shown.count { groupOf(it) != Group.Automated && stateGroup(it) == Group.Working },
        )
    }
}

/** The switcher is offered only when there is something to switch between. */
fun showsSwitcher(profiles: List<ProfileCount>): Boolean = profiles.size > 1

/** [f], or All when it names a profile the fleet no longer has (or there is nothing to switch). */
fun effectiveFilter(f: ProfileFilter, profiles: List<ProfileCount>): ProfileFilter = when {
    !showsSwitcher(profiles) -> ProfileFilter.All
    f is ProfileFilter.Only && profiles.none { it.id == f.id } -> ProfileFilter.All
    else -> f
}

/**
 * The filter [step] places along All → each profile (in [profiles]' order) → All from [current]:
 * 1 is the next, -1 the one before. A [current] the fleet no longer has counts as All.
 */
fun cycleFilter(current: ProfileFilter, profiles: List<ProfileCount>, step: Int = 1): ProfileFilter {
    val ring = listOf<ProfileFilter>(ProfileFilter.All) + profiles.map { ProfileFilter.Only(it.id) }
    val at = ring.indexOf(current).coerceAtLeast(0)
    return ring[((at + step) % ring.size + ring.size) % ring.size]
}

/**
 * What a tap on the profile chip shows: the filter shown before [current] ([previous]), so a tap flips
 * between the last two; the next along [cycleFilter] when there is no previous one yet, it is
 * [current], or it names a profile the fleet no longer has.
 */
fun quickSwitchFilter(current: ProfileFilter, previous: ProfileFilter?, profiles: List<ProfileCount>): ProfileFilter = when {
    previous == null || previous == current -> cycleFilter(current, profiles)
    previous is ProfileFilter.Only && profiles.none { it.id == previous.id } -> cycleFilter(current, profiles)
    else -> previous
}

/** The name a row's tag shows: the session's own label, else the fleet's, else the id. */
fun profileLabelOf(s: FleetSession, profiles: List<ProfileCount>): String? {
    val id = s.profile ?: return null
    return s.profileLabel?.ifEmpty { null } ?: profiles.firstOrNull { it.id == id }?.label ?: id
}

/**
 * Whether a dispatch to [m] may name a profile: its agent serves profiles, and so does the server
 * (an older server drops the field, and the session would start in the default profile).
 */
fun takesProfile(snap: Snapshot, m: MachineInfo): Boolean =
    Capability.PROFILES in snap.serverCapabilities && Capability.PROFILES in m.capabilities

/**
 * The profiles a new session on [machine] (null: placed by the server) can start in: those its
 * agent serves, when it and the server take a profile. Empty when there is no choice to offer.
 */
fun profileOptions(snap: Snapshot, machine: String?): List<ProfileOption> {
    val seen = LinkedHashMap<String, Seen>()
    snap.machines
        .filter { it.online && Capability.DISPATCH in it.capabilities && it.matchesTarget(machine) && takesProfile(snap, it) }
        .forEach { seen.addMachine(it) }
    return ordered(seen.values).map { ProfileOption(it.id, it.label ?: it.id, it.default) }
}

/** Where a new session goes: the machine (null: the server places it) and the profile to name. */
data class DispatchTarget(val machine: String?, val profile: String?)

/**
 * The profile a new session names: the one picked in the form, else the filter's; none for All (the
 * machine's default). Named only where it can be honoured ([profileOptions]). Placed by the server,
 * a profile only one machine serves sends the session to that machine.
 */
fun dispatchTarget(snap: Snapshot, machine: String?, filter: ProfileFilter, picked: String?): DispatchTarget {
    val wanted = picked ?: (filter as? ProfileFilter.Only)?.id ?: return DispatchTarget(machine, null)
    if (profileOptions(snap, machine).none { it.id == wanted }) return DispatchTarget(machine, null)
    if (machine != null) return DispatchTarget(machine, wanted)
    val serving = snap.machines.filter { m ->
        m.online && Capability.DISPATCH in m.capabilities && takesProfile(snap, m) && m.profiles.any { it.id == wanted && !it.missing }
    }
    return DispatchTarget(serving.singleOrNull()?.name, wanted)
}
