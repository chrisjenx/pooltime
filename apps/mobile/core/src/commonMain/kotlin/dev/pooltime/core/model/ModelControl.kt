package dev.pooltime.core.model

import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.ModelInfo
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.sessions.matchesTarget

/** Whether the server and [machine]'s agent both change models: the control shows only then. */
fun modelControlSupported(snap: Snapshot?, machine: MachineInfo?): Boolean =
    snap != null && machine != null && ServerCapability.SESSION_MODEL in snap.serverCapabilities && Capability.SESSION_MODEL in machine.capabilities

/**
 * Whether a new session may name a model and effort: the server takes them, and an online machine
 * matching [machine] (a name, `@remote`/`@local`, or null for any) does.
 */
fun newSessionModelSupported(snap: Snapshot?, machine: String?): Boolean =
    snap != null && ServerCapability.SESSION_MODEL in snap.serverCapabilities &&
        snap.machines.any { it.online && it.matchesTarget(machine) && Capability.SESSION_MODEL in it.capabilities }

/** A model change this screen sent: on its way, or refused. [model] and [effort] as sent (null kept). */
sealed interface ModelOp {
    val model: String?
    val effort: String?

    data class Sending(override val model: String?, override val effort: String?) : ModelOp

    /**
     * Refused with [error]. Kept until another change is sent, or the session's flags move off
     * [modelFlag] and [effortFlag] (it was changed elsewhere).
     */
    data class Failed(
        override val model: String?,
        override val effort: String?,
        val error: String,
        val modelFlag: String?,
        val effortFlag: String?,
    ) : ModelOp
}

/** What the session runs on, read from its row, for the button, the sheet and Details. */
data class ModelReadout(
    /** The button's label of what it runs on. */
    val label: ModelLabel,
    /** The family of that model (`opus`), for `in use` on the sheet; null for a pool route. */
    val family: String?,
    /** The effort now: the last answer's, else the flag's; null when not known. */
    val effort: String?,
    /** No `--effort`: the effort comes from the profile's settings or the model. */
    val effortFromProfile: Boolean,
    /** The last answer's model id and what it restarts with, for Details. */
    val answered: String?,
    val modelFlag: String?,
    val effortFlag: String?,
    /** Set when the environment fixes the effort (`CLAUDE_CODE_EFFORT_LEVEL`). */
    val effortFixedBy: String?,
    /** The session's machine, for the sheet's lines. */
    val machine: String,
    /** When a change made now applies. */
    val applies: ModelApplies,
)

fun readout(s: FleetSession, info: ModelInfo): ModelReadout {
    val label = buttonLabel(info)
    return ModelReadout(
        label = label,
        family = modelFamily(currentModelId(info)),
        effort = info.effort?.takeIf { it.isNotBlank() } ?: info.effortFlag?.takeIf { it.isNotBlank() },
        effortFromProfile = info.effortFlag.isNullOrBlank(),
        answered = info.model?.takeIf { it.isNotBlank() },
        modelFlag = info.modelFlag?.takeIf { it.isNotBlank() },
        effortFlag = info.effortFlag?.takeIf { it.isNotBlank() },
        effortFixedBy = info.effortFixedBy?.takeIf { it.isNotBlank() },
        machine = s.machine,
        applies = modelApplies(s),
    )
}

/** The session screen's model button and sheet. */
sealed interface ModelControl {
    /** No button: the server or the agent is too old, or the session has no model info. */
    data object Hidden : ModelControl

    sealed interface Shown : ModelControl {
        val now: ModelReadout

        /** Its machine is online and the session is live: the button can be tapped. */
        val enabled: Boolean
    }

    data class Idle(override val now: ModelReadout, override val enabled: Boolean) : Shown

    /**
     * A change on its way ([sending]: this screen's call has not been answered) or waiting for the
     * turn to end; [to] is its label.
     */
    data class Pending(
        override val now: ModelReadout,
        override val enabled: Boolean,
        val to: ModelLabel,
        val model: String?,
        val effort: String?,
        val sending: Boolean,
    ) : Shown

    /** The last change failed with [error]; the button shows what it still runs on ([now]). */
    data class Failed(
        override val now: ModelReadout,
        override val enabled: Boolean,
        val to: ModelLabel,
        val model: String?,
        val effort: String?,
        val error: String,
    ) : Shown
}

/** [op] if it still holds for [info]: a failure is dropped once the flags changed elsewhere. */
fun liveOp(op: ModelOp?, info: ModelInfo?): ModelOp? = when (op) {
    is ModelOp.Failed -> op.takeIf { info == null || (info.modelFlag == op.modelFlag && info.effortFlag == op.effortFlag) }
    else -> op
}

/**
 * The control for session [s] on [machine]: hidden unless both ends support it and the row has
 * model info; this screen's [op] first (sending, or its failure), then the agent's pending change
 * (waiting, or failed), else idle. [live]: the machine is online and the session listed live.
 */
fun modelControl(s: FleetSession?, machine: MachineInfo?, snap: Snapshot?, op: ModelOp?, live: Boolean): ModelControl {
    val info = s?.modelInfo ?: return ModelControl.Hidden
    if (!modelControlSupported(snap, machine)) return ModelControl.Hidden
    val now = readout(s, info)
    val enabled = live && machine?.online == true
    val pending = info.pending
    return when {
        op is ModelOp.Sending -> ModelControl.Pending(now, false, choiceLabel(info, op.model, op.effort), op.model, op.effort, sending = true)
        op is ModelOp.Failed -> ModelControl.Failed(now, enabled, choiceLabel(info, op.model, op.effort), op.model, op.effort, op.error)
        pending != null && pending.error != null ->
            ModelControl.Failed(now, enabled, choiceLabel(info, pending.model, pending.effort), pending.model, pending.effort, pending.error)
        pending != null -> ModelControl.Pending(now, enabled, choiceLabel(info, pending.model, pending.effort), pending.model, pending.effort, sending = false)
        else -> ModelControl.Idle(now, enabled)
    }
}

/** TalkBack's words for the button. */
fun modelButtonDescription(c: ModelControl.Shown): String = when (c) {
    is ModelControl.Idle -> "Model ${c.now.label.model}" + (c.now.label.effort?.let { ", effort $it" } ?: "") + ". Change"
    is ModelControl.Pending -> "Switching to ${c.to.text}"
    is ModelControl.Failed -> "Model change failed. Still ${c.now.label.model}"
}

/** The snackbar for a change's answer ([dev.pooltime.core.proto.ModelChange]). */
fun modelChangeMessage(change: String?, to: ModelLabel): String = when (change) {
    dev.pooltime.core.proto.ModelChange.AFTER_TURN -> "Switches when this turn ends"
    dev.pooltime.core.proto.ModelChange.NEXT_START -> "Applies with your next message"
    else -> "Now on ${to.text}"
}

/** The snackbar for a change that failed. */
fun modelFailedMessage(to: ModelLabel): String = "Couldn't switch to ${to.text}"
