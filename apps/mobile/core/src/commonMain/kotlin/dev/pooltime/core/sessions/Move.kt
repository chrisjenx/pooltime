package dev.pooltime.core.sessions

import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.MachineLocation
import dev.pooltime.core.proto.MoveStep
import dev.pooltime.core.proto.Moving
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.proto.effectiveLocation

/** Where a session's move stands, for what its menu offers (the view's `move_phase`). */
enum class MovePhase {
    /** Under way and not committed: it can be aborted. */
    Abortable,
    Aborting,

    /** The target owns the session now; it is still starting it there. */
    Committed,

    /** Ended, or the target runs it: a new move may start. */
    Over,
}

fun movePhase(step: MoveStep): MovePhase = when (step) {
    MoveStep.Committed, MoveStep.Resuming -> MovePhase.Committed
    MoveStep.Aborting -> MovePhase.Aborting
    MoveStep.Running, MoveStep.CleaningUp, MoveStep.Done, MoveStep.Aborted, MoveStep.Failed -> MovePhase.Over
    // A newer server's step: the server refuses an abort that no longer applies.
    else -> MovePhase.Abortable
}

/** A move step for people: `winding down`, `packing`. */
fun stepWords(step: MoveStep): String = step.wire.replace('_', ' ')

/** How a session's move note looks. */
enum class MoveTone {
    /** Under way, nothing to say. */
    Busy,

    /** A detail: progress worth a look, or a warning (`schedule not restored`). */
    Warning,
    Error,

    /** Over, nothing to say. */
    Quiet,
}

data class MoveNote(val text: String, val tone: MoveTone)

/**
 * What a session says of its move (the view's `move_note`): `moving → mini-1 · packing`,
 * `move failed: <error>`, `moved from laptop · schedule not restored`.
 */
fun moveNote(m: Moving): MoveNote {
    val landed = m.step == MoveStep.Running || m.step == MoveStep.CleaningUp || m.step == MoveStep.Done
    val ended = m.step == MoveStep.Aborted || m.step == MoveStep.Failed
    val head = when {
        landed -> "moved from ${m.from}"
        ended -> "move aborted"
        else -> "moving → ${m.to} · ${stepWords(m.step)}"
    }
    m.error?.let { e ->
        val text = if (landed || movePhase(m.step) == MovePhase.Committed) "$head · $e" else "move failed: $e"
        return MoveNote(text, MoveTone.Error)
    }
    return when {
        m.detail != null -> MoveNote("$head · ${m.detail}", MoveTone.Warning)
        landed || ended -> MoveNote(head, MoveTone.Quiet)
        else -> MoveNote(head, MoveTone.Busy)
    }
}

/** The fleet server moves sessions: an older one doesn't, and the action is hidden. */
fun canMove(snap: Snapshot?): Boolean = snap != null && ServerCapability.MOVE in snap.serverCapabilities

/** A place a session can move to: [to] is what the request sends. */
data class MoveChoice(val label: String, val detail: String, val to: String)

/** The machines that can take [s]: online, not its own, moving sessions, serving its profile. */
private fun moveTargets(snap: Snapshot, s: FleetSession): List<MachineInfo> =
    snap.machines.filter { m ->
        m.online && m.name != s.machine && Capability.MOVE in m.capabilities &&
            (s.profile == null || m.profiles.any { it.id == s.profile })
    }

/**
 * Where [s] can move: `@remote` and `@local` (each when a machine there can take it, the server
 * picking which), then each machine that can take it.
 */
fun moveChoices(snap: Snapshot, s: FleetSession): List<MoveChoice> {
    val targets = moveTargets(snap, s)
    val locations = MachineLocation.ALL.mapNotNull { loc ->
        val there = targets.filter { it.effectiveLocation == loc }.map { it.name }
        if (there.isEmpty()) null else MoveChoice(locationTarget(loc), "the server picks: ${there.joinToString(", ")}", locationTarget(loc))
    }
    return locations + targets.map { MoveChoice(it.name, it.effectiveLocation, it.name) }
}

/** Why [s] can't be moved now (offered, but greyed out with this); null when it can. */
fun moveBlocked(snap: Snapshot, s: FleetSession): String? {
    val own = snap.machines.firstOrNull { it.name == s.machine }
    return when {
        own != null && Capability.MOVE !in own.capabilities -> "Update pooltime on ${s.machine} to move its sessions."
        moveTargets(snap, s).isEmpty() -> "No other online machine can take it."
        else -> null
    }
}
