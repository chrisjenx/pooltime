package dev.pooltime.core.proto

import kotlinx.serialization.KSerializer
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.Transient
import kotlinx.serialization.descriptors.PrimitiveKind
import kotlinx.serialization.descriptors.PrimitiveSerialDescriptor
import kotlinx.serialization.encoding.Decoder
import kotlinx.serialization.encoding.Encoder
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject

/** Wire types of the fleet server (`src/fleet/proto.rs`), JSON snake_case. Only what a view reads. */
const val PROTOCOL_VERSION: Int = 1
const val VERSION_HEADER: String = "x-pooltime-fleet"

/** Lenient: unknown fields from a newer server are ignored, missing ones take defaults. */
val FleetJson: Json = Json {
    ignoreUnknownKeys = true
    explicitNulls = false
    coerceInputValues = true
    encodeDefaults = true
}

@Serializable(with = SessionStateSerializer::class)
enum class SessionState(val wire: String) {
    Working("working"),
    Blocked("blocked"),
    Done("done"),
    Failed("failed"),
    Stopped("stopped"),
    Unknown("unknown"),
}

@Serializable(with = SessionStatusSerializer::class)
enum class SessionStatus(val wire: String) {
    Busy("busy"),
    Waiting("waiting"),
    Idle("idle"),
    Unknown("unknown"),
}

/** Like Rust's `#[serde(other)]`: a value this build doesn't know decodes to `Unknown`. */
object SessionStateSerializer : KSerializer<SessionState> {
    override val descriptor = PrimitiveSerialDescriptor("SessionState", PrimitiveKind.STRING)
    override fun serialize(encoder: Encoder, value: SessionState) = encoder.encodeString(value.wire)
    override fun deserialize(decoder: Decoder): SessionState {
        val s = decoder.decodeString()
        return SessionState.entries.firstOrNull { it.wire == s } ?: SessionState.Unknown
    }
}

object SessionStatusSerializer : KSerializer<SessionStatus> {
    override val descriptor = PrimitiveSerialDescriptor("SessionStatus", PrimitiveKind.STRING)
    override fun serialize(encoder: Encoder, value: SessionStatus) = encoder.encodeString(value.wire)
    override fun deserialize(decoder: Decoder): SessionStatus {
        val s = decoder.decodeString()
        return SessionStatus.entries.firstOrNull { it.wire == s } ?: SessionStatus.Unknown
    }
}

/** What a session is really doing, which its `state` does not say (Rust `ActivityKind`). */
@Serializable(with = ActivityKindSerializer::class)
enum class ActivityKind(val wire: String) {
    /** Running a turn. */
    Active("active"),
    /** No turn running, but subagents or other background tasks it started are. */
    Background("background"),
    /** Nothing running; only a scheduled wake-up (cron, loop) is pending. */
    Scheduled("scheduled"),
    /** Claude Code says working, but nothing runs or is scheduled. */
    Idle("idle"),
    /** Claude Code says working, but its turn keeps failing to reach the model API (retrying). */
    Stalled("stalled"),
    Unknown("unknown"),
}

object ActivityKindSerializer : KSerializer<ActivityKind> {
    override val descriptor = PrimitiveSerialDescriptor("ActivityKind", PrimitiveKind.STRING)
    override fun serialize(encoder: Encoder, value: ActivityKind) = encoder.encodeString(value.wire)
    override fun deserialize(decoder: Decoder): ActivityKind {
        val s = decoder.decodeString()
        return ActivityKind.entries.firstOrNull { it.wire == s } ?: ActivityKind.Unknown
    }
}

/** The agent's reading of a session's activity, with words for the list. Absent from older agents. */
@Serializable
data class Activity(
    val kind: ActivityKind = ActivityKind.Unknown,
    /** Why, in a few words: `waiting on 2 subagents`, `next wake-up daily 08:17`, `idle`. */
    val label: String = "",
    /** The schedule of its latest wake-up as a cron expression, when known. */
    val wake: String? = null,
    /** Unix ms its transcript was last written; only set when not active. */
    val since: Long? = null,
)

@Serializable
data class Repo(
    val name: String = "",
    val path: String = "",
    /** `owner/repo` of its GitHub origin. */
    val project: String? = null,
)

@Serializable
data class Load(
    val cores: Int = 0,
    val load1: Double? = null,
    @SerialName("mem_free") val memFree: Double? = null,
    @SerialName("swap_used_mb") val swapUsedMb: Double? = null,
    val custom: Double? = null,
    /** The machine is short of memory (swapping hard, or the system says so); null from older agents. */
    @SerialName("mem_pressure") val memPressure: Boolean? = null,
    /** What the processor and memory go to; null from older agents. */
    val usage: Usage? = null,
    /** How quickly it starts a program; null from older agents and until measured. */
    val starts: Starts? = null,
)

/** How a machine responds: the load doesn't say it, as that is high on machines nobody waits for too. */
@Serializable
data class Starts(
    /** Whoever uses the machine waits for it. */
    val slow: Boolean = false,
    /** Programs started a second, in round numbers; only when they are many. */
    @SerialName("per_sec") val perSec: Int? = null,
    /** The project that starts most of them. */
    val project: String? = null,
)

/** What uses a machine, averaged over the last [secs] seconds (0 until it has measured). */
@Serializable
data class Usage(
    /** Cores in use, every user's processes counted. */
    val cores: Double = 0.0,
    val secs: Int = 0,
    /** The part of [cores] no group holds: the system, and small groups. */
    @SerialName("other_cores") val otherCores: Double = 0.0,
    /** The most cores first. */
    val groups: List<UsageGroup> = emptyList(),
)

/** Processes that belong together: an emulator, a worktree's build daemon, a session's shells. */
@Serializable
data class UsageGroup(
    /** `emulator`, `gradle daemon`, ..., or the program's name. */
    val kind: String = "",
    /** The emulator's or simulator's name. */
    val detail: String? = null,
    /** A simulator's device id. */
    val device: String? = null,
    val project: String? = null,
    val worktree: String? = null,
    /** The id of the session that started it, listed or not. */
    val session: String? = null,
    /** Other sessions that used it, by id. */
    @SerialName("shared_with") val sharedWith: List<String> = emptyList(),
    val cores: Double = 0.0,
    @SerialName("mem_bytes") val memBytes: Long = 0,
    val procs: Int = 0,
    /** None of its sessions is on this machine any more. */
    @SerialName("left_behind") val leftBehind: Boolean = false,
    /** Something wasteful about how it runs, and what to do, in words. */
    val warning: String? = null,
)

@Serializable
data class CommandInfo(
    val name: String = "",
    /** `command` or `skill`. */
    val kind: String = "",
    val description: String = "",
    val repo: String? = null,
)

@Serializable
data class WorktreeInfo(
    val repo: String = "",
    val path: String = "",
    val branch: String? = null,
    val bytes: Long? = null,
    val merged: Boolean = false,
    val dirty: Boolean = false,
    val unpushed: Boolean = false,
    @SerialName("in_use") val inUse: Boolean = false,
    @SerialName("idle_secs") val idleSecs: Long? = null,
    val removable: Boolean = false,
)

@Serializable
data class Resources(
    @SerialName("disk_free_bytes") val diskFreeBytes: Long? = null,
    @SerialName("disk_total_bytes") val diskTotalBytes: Long? = null,
    @SerialName("mem_total_bytes") val memTotalBytes: Long? = null,
    val worktrees: List<WorktreeInfo> = emptyList(),
    /** What was cleaned up, most recent first, at most 20. */
    val cleaned: List<Cleanup> = emptyList(),
    /** What takes the disk's space, largest first; empty until measured, and from older agents. */
    @SerialName("disk_use") val diskUse: List<DiskUse> = emptyList(),
    val commands: List<CommandInfo> = emptyList(),
)

/** Something the agent's cleanup removed. */
@Serializable
data class Cleanup(
    /** Unix ms. */
    val at: Long = 0,
    val path: String = "",
    val bytes: Long = 0,
    val reason: String = "",
)

/** The space one tool's files take. */
@Serializable
data class DiskUse(
    /** `Gradle`, `Android emulators`, `Worktrees`, ... */
    val name: String = "",
    val bytes: Long = 0,
    /** The cleanup removes old ones by itself. */
    val trimmed: Boolean = false,
)

@Serializable
data class PrBadge(val number: Long = 0, val url: String = "", val state: String = "")

@Serializable
data class PrInfo(
    val number: Long = 0,
    val url: String = "",
    val title: String = "",
    /** `open`, `merged`, `closed`, `draft`, or empty when unknown. */
    val state: String = "",
    @SerialName("checks_passed") val checksPassed: Int = 0,
    @SerialName("checks_failed") val checksFailed: Int = 0,
    @SerialName("checks_pending") val checksPending: Int = 0,
)

/** An automated session's tag ([FleetSession.automated]). */
@Serializable
data class Automated(
    /** Where the answer it waits for comes from (`Slack`): kept until the session clears it. */
    @SerialName("waiting_on") val waitingOn: String? = null,
    /** Why it couldn't be removed once finished. */
    val kept: String? = null,
)

/** Who says a session needs its owner ([NeedsYou.source]). */
@Serializable(with = FlagSourceSerializer::class)
enum class FlagSource(val wire: String) {
    /** The session's agent said so. */
    Agent("agent"),
    /** A background shell of the session waits on the owner: pooltime's reading of its script. */
    Shell("shell"),
    /** One a newer server has that this build doesn't know: taken as the agent's. */
    Unknown("unknown"),
}

object FlagSourceSerializer : KSerializer<FlagSource> {
    override val descriptor = PrimitiveSerialDescriptor("FlagSource", PrimitiveKind.STRING)
    override fun serialize(encoder: Encoder, value: FlagSource) = encoder.encodeString(value.wire)
    override fun deserialize(decoder: Decoder): FlagSource {
        val s = decoder.decodeString()
        return FlagSource.entries.firstOrNull { it.wire == s } ?: FlagSource.Unknown
    }
}

/** What a session needs its owner to do, which it may while it works ([FleetSession.needsYou]). */
@Serializable
data class NeedsYou(
    /** One line that starts with a verb (`Plug in your iPhone`), at most 120 characters. */
    val what: String = "",
    /** The session has nothing else to do meanwhile. */
    val blocked: Boolean = false,
    val source: FlagSource = FlagSource.Unknown,
    /** The shell that waits, when [source] is one. */
    @SerialName("shell_id") val shellId: String? = null,
    /** Unix ms. */
    val since: Long = 0,
    /** Its process is gone, as the server saw: nothing takes it down any more. */
    val ended: Boolean = false,
)

/** A plan that waits to be approved (`proto::OpenPlan`, `types::WholePlan`). */
@Serializable
data class OpenPlan(
    /** The id of its call. */
    val id: String = "",
    val text: String = "",
    /** [text] is only its start. */
    val cut: Boolean = false,
)

/** What a session last told its owner, until it has something newer ([FleetSession.news]). */
@Serializable
data class SessionNews(
    /** One line: all the owner has not seen yet, the newest first (` · ` between them); once seen, the last. */
    val text: String = "",
    /** Unix microseconds: when the newest was told. What names it when it was seen. */
    val at: Long = 0,
    val seen: Boolean = false,
)

/** The session whose board has what another one waits for: the server's to say. */
@Serializable
data class With(
    val name: String = "",
    val session: String = "",
    /** Not on its board yet: a question that just came up in a session it looks after. */
    val pending: Boolean = false,
)

/** A question dialog as the session's machine knows it (`OpenQuestion`), when its conversation doesn't show it. */
@Serializable
data class OpenQuestion(
    /** One of pooltime's own, as nobody knows its call's id. */
    @SerialName("tool_use_id") val toolUseId: String = "",
    val questions: List<AskedQuestion> = emptyList(),
    /** When it came up (Unix ms). */
    val at: Long? = null,
)

/** The first question of a dialog, and how many more there are with it. */
@Serializable
data class DialogLine(val text: String = "", val more: Int = 0)

@Serializable
data class AskedQuestion(
    val question: String = "",
    val header: String? = null,
    /** Whether it takes several; false also where nobody knows. */
    @SerialName("multi_select") val multiSelect: Boolean = false,
    val options: List<AskedOption> = emptyList(),
)

@Serializable
data class AskedOption(
    val label: String = "",
    val description: String? = null,
    /** What it would look like, where Claude Code shows that beside it. This app doesn't. */
    val preview: String? = null,
)

/** A session as the server lists it: the machine holding it plus `SessionInfo` (flattened). */
@Serializable
data class FleetSession(
    val machine: String = "",
    @SerialName("session_id") val sessionId: String = "",
    @SerialName("job_id") val jobId: String = "",
    /** Other ids it goes by: the transcript it runs now, and those before a move. */
    @SerialName("other_ids") val otherIds: List<String> = emptyList(),
    val name: String = "",
    val cwd: String = "",
    @SerialName("project_dir") val projectDir: String = "",
    val project: String = "",
    val kind: String = "",
    val state: SessionState = SessionState.Unknown,
    val status: SessionStatus? = null,
    @SerialName("waiting_for") val waitingFor: String? = null,
    /** The question dialog open in it that takes an answer from here (its call's id); null from older agents. */
    @SerialName("dialog_hook") val dialogHook: String? = null,
    /** The question dialog it waits at (its call's id), where its transcript shows exactly one; null from older agents. */
    val dialog: String? = null,
    /** Several question dialogs of it are open: nobody knows which of them it waits at. */
    val dialogs: Boolean = false,
    /** That dialog was open in a process that is gone: no answer can go into it. */
    @SerialName("dialog_ended") val dialogEnded: Boolean = false,
    /** The plan it waits for an answer to; null from older agents. */
    val plan: OpenPlan? = null,
    /** What its one open dialog asks, there before that has an id; null from older agents. */
    val asked: DialogLine? = null,
    /** That dialog in full, only where the conversation doesn't have it; null from older agents. */
    val question: OpenQuestion? = null,
    /** The permission prompts of it that can be answered from here, the oldest first: their ids alone. */
    @SerialName("prompt_hooks") val promptHooks: List<String> = emptyList(),
    /** Only Claude Code's reading of its text says that it waits, while it keeps a live board; the server's to say. */
    val guessed: Boolean = false,
    /** Another session has what this one waits for on its board; null from older servers. */
    val with: With? = null,
    @SerialName("started_at") val startedAt: Long? = null,
    val detail: String? = null,
    val needs: String? = null,
    val pr: PrBadge? = null,
    val prs: List<PrInfo> = emptyList(),
    @SerialName("created_at") val createdAt: Long? = null,
    val pinned: Boolean = false,
    @SerialName("pin_order") val pinOrder: Int? = null,
    val order: Long? = null,
    @SerialName("finished_at") val finishedAt: Long? = null,
    val color: String? = null,
    @SerialName("worktree_branch") val worktreeBranch: String? = null,
    val degraded: Boolean = false,
    val activity: Activity? = null,
    /** The Claude Code profile (settings dir id: `claude-work`, `default`); null from older agents. */
    val profile: String? = null,
    /** The profile's display name ("Work"). */
    @SerialName("profile_label") val profileLabel: String? = null,
    /** The command that attaches to this session in its own profile. */
    @SerialName("attach_cmd") val attachCmd: String? = null,
    /** Loopback ports the session's processes listen on (agents with [Capability.TUNNEL]). */
    val ports: List<PortInfo> = emptyList(),
    /** Why the server put it on its machine, for sessions it placed lately; null otherwise and from older servers. */
    val placement: Placement? = null,
    /** The move to another machine it is part of, while one runs and for a while after it ended. */
    val moving: Moving? = null,
    /** The machine it was moved here from, once a move finished. */
    @SerialName("moved_from") val movedFrom: String? = null,
    /**
     * Set on rows of [Snapshot.offlineSessions] only: Unix ms its machine was last heard from.
     * Null for live sessions and from older servers.
     */
    @SerialName("offline_since") val offlineSince: Long? = null,
    /** Set on a session tagged automated: started by a schedule or another session, not by the owner. */
    val automated: Automated? = null,
    /**
     * Bytes on disk of the folder of its own a session with no project runs in, once measured;
     * null for sessions in a repo and from older agents.
     */
    @SerialName("folder_bytes") val folderBytes: Long? = null,
    /** What the agent's cleanup did to its folder after it finished (`worktree removed (PR #42 merged)`). */
    val cleaned: String? = null,
    /** Its model and effort, and a change waiting or failed (agents with [Capability.SESSION_MODEL]); null from older agents. */
    @SerialName("model_info") val modelInfo: ModelInfo? = null,
    /** What it needs its owner to do; null when nothing, and from older servers. */
    @SerialName("needs_you") val needsYou: NeedsYou? = null,
    /** What it last told its owner; null when it has something newer, and from older servers. */
    val news: SessionNews? = null,
    /** The questions it keeps for its owner; null when it publishes no board, and from older agents. */
    val board: dev.pooltime.core.board.BoardInfo? = null,
    /** An assistant looks after it, or it is that assistant: whose alert tells of what it waits for. Null from older servers. */
    @SerialName("alerts_with") val alertsWith: AlertsWith? = null,
    /** The flag taken off [needsYou] because it was dismissed here, while the server still lists it. */
    @Transient val dismissed: NeedsYou? = null,
    /** What Claude Code read in its text, taken off [needs] as it is only a guess ([guessed]). */
    @Transient val guess: String? = null,
    /** It shows a reply just sent from here as taken up, before its agent says what became of that. */
    @Transient val unsettled: Boolean = false,
)

/** Whose alert tells of what a session waits for, so that it sends none itself (`proto::AlertsWith`). */
@Serializable
data class AlertsWith(
    /** The assistant's list. */
    val list: String = "",
    /** The assistant's session. */
    val session: String = "",
    /** It waits for something now that only its owner can settle; or it is the assistant, and a question of its list is open. */
    val waits: Boolean = false,
    /** Since when that session waits for it (Unix ms); null where nobody saw it begin. */
    val since: Long? = null,
)

/**
 * A session's model and effort (`proto::ModelInfo`). Every field is optional: [model] and [effort]
 * are the last answer's, [modelFlag] and [effortFlag] what the session (re)starts with (Claude
 * Code's `respawnFlags`, where a pick made anywhere lands).
 */
@Serializable
data class ModelInfo(
    /** The last answer's model id (`claude-opus-5-5`, or a pool route such as `gpt-6-sol`). */
    val model: String? = null,
    /** The last answer's effort (`high`). */
    val effort: String? = null,
    /** `--model` it (re)starts with (`opus`, or a full id). */
    @SerialName("model_flag") val modelFlag: String? = null,
    /** `--effort` it (re)starts with; null when the profile's settings or the model decide. */
    @SerialName("effort_flag") val effortFlag: String? = null,
    /** Set (`CLAUDE_CODE_EFFORT_LEVEL`) when the environment fixes the effort, so a pick does nothing. */
    @SerialName("effort_fixed_by") val effortFixedBy: String? = null,
    /** A change waiting for the current turn to end, or (with [PendingModel.error]) the last one that failed. */
    val pending: PendingModel? = null,
)

/** A model or effort change the agent holds until the session's turn ends (`proto::PendingModel`). */
@Serializable
data class PendingModel(
    /** The asked-for model (`sonnet`, `default`); null keeps it. */
    val model: String? = null,
    /** The asked-for effort (`low`, `default`); null keeps it. */
    val effort: String? = null,
    /** Unix ms it was asked for. */
    val since: Long = 0,
    /** Why applying it failed; null while it waits. */
    val error: String? = null,
)

/** What [CommandResult.modelChange] says about a model change. */
object ModelChange {
    /** The session restarted on it now. */
    const val APPLIED = "applied"

    /** It was stopped: it starts on it with the next message. */
    const val NEXT_START = "next_start"

    /** It was mid-turn: it switches when the turn ends ([ModelInfo.pending] until then). */
    const val AFTER_TURN = "after_turn"
}

/** Where a move of a session between machines is (`proto::MoveStep`). */
@Serializable(with = MoveStepSerializer::class)
enum class MoveStep(val wire: String) {
    Requested("requested"),
    WindingDown("winding_down"),
    Stopping("stopping"),
    Packing("packing"),
    Uploading("uploading"),
    Uploaded("uploaded"),
    Downloading("downloading"),
    Cloning("cloning"),
    Unpacking("unpacking"),
    Prepared("prepared"),
    Committed("committed"),
    Resuming("resuming"),
    Running("running"),
    CleaningUp("cleaning_up"),
    Done("done"),
    Aborting("aborting"),
    Aborted("aborted"),
    Failed("failed"),
    /** A step a newer server has that this build doesn't know. */
    Unknown("unknown"),
}

object MoveStepSerializer : KSerializer<MoveStep> {
    override val descriptor = PrimitiveSerialDescriptor("MoveStep", PrimitiveKind.STRING)
    override fun serialize(encoder: Encoder, value: MoveStep) = encoder.encodeString(value.wire)
    override fun deserialize(decoder: Decoder): MoveStep {
        val s = decoder.decodeString()
        return MoveStep.entries.firstOrNull { it.wire == s } ?: MoveStep.Unknown
    }
}

/** A session's move as the server sees it (`proto::Moving`, [FleetSession.moving]). */
@Serializable
data class Moving(
    @SerialName("move_id") val moveId: String = "",
    /** The machine it moves to. */
    val to: String = "",
    /** The machine it moves from. */
    val from: String = "",
    val step: MoveStep = MoveStep.Unknown,
    /** Progress or a warning for people (`cloning 40%`, `schedule not restored`). */
    val detail: String? = null,
    val error: String? = null,
    /** RFC 3339 time the move was asked for. */
    @SerialName("started_at") val startedAt: String = "",
)

/** `POST /fleet/v1/sessions/{id}/move`: [to] is a machine's name, `@remote` or `@local`. */
@Serializable
data class MoveRequest(
    val to: String,
    /** Skip the wind-down (whatever runs is stopped) and let an older Claude Code take it. */
    val force: Boolean = false,
)

/** The server's `202` to a move: the move's id and the machine it resolved the target to. */
@Serializable
data class MoveStarted(@SerialName("move_id") val moveId: String = "", val to: String = "")

/** A move as the server records it (`GET /fleet/v1/moves/{id}`, the abort's answer). Only what a view reads. */
@Serializable
data class MoveRecord(
    val id: String = "",
    @SerialName("session_id") val sessionId: String = "",
    val from: String = "",
    val to: String = "",
    val state: MoveStep = MoveStep.Unknown,
    val detail: String? = null,
    val error: String? = null,
)

/**
 * Why a new session went to its machine (`proto::Placement`): the server's own one-line [summary]
 * and, when every machine was short, a [warning]. The numbers are what the choice was made on.
 */
@Serializable
data class Placement(
    val machine: String = "",
    /** `least_loaded`, `kept_off_light`, `light_preferred`, `all_busy`, `all_under_pressure`, `requested`, `only_choice`. */
    val rule: String = "",
    /** One line: `mini-a: least loaded · busy 6/12 · load 6.0/18 · 22.0 GB free`. */
    val summary: String = "",
    /** Set when it started somewhere over capacity or short of memory. */
    val warning: String? = null,
    /** The project's weight. */
    val weight: Double = 0.0,
    /** The machine's weighted busy count including this session, and its capacity. */
    val busy: Double = 0.0,
    val capacity: Double = 0.0,
    val load1: Double? = null,
    val cores: Int = 0,
    @SerialName("mem_free_bytes") val memFreeBytes: Long? = null,
    @SerialName("swap_used_mb") val swapUsedMb: Double? = null,
    @SerialName("mem_pressure") val memPressure: Boolean = false,
)

/** A project's weight next to what it is seen to cost (`GET /fleet/v1/weights`, one row). */
@Serializable
data class ProjectWeight(
    val project: String = "",
    /** The weight placement uses (medium, 2, when not configured). */
    val weight: Double = 2.0,
    /** `heavy`, `medium`, `light`, or the number. */
    @SerialName("class") val weightClass: String = "",
    /** Set in the server's `[fleet.weights]`. */
    val configured: Boolean = false,
    /** The median cost seen over the last week, in weight units; null before any sample. */
    val observed: Double? = null,
    /** Sessions the samples came from. */
    val sessions: Int = 0,
    /** A weight it behaves like, when that is clearly off its weight. */
    val suggested: Double? = null,
    @SerialName("suggested_class") val suggestedClass: String? = null,
)

/** `GET`/`POST /fleet/v1/weights`: every project's weight, and whether this token may set them. */
@Serializable
data class Weights(
    val weights: List<ProjectWeight> = emptyList(),
    /** An admin token, and a server with a `config.toml` to write. */
    @SerialName("can_apply") val canApply: Boolean = false,
)

/** One Claude Code profile (settings dir) a machine's agent serves (`proto::ProfileInfo`). */
@Serializable
data class ProfileInfo(
    val id: String = "",
    val label: String = "",
    /** New sessions start here when a dispatch names no profile. */
    val default: Boolean = false,
    /** Its settings point Claude Code at a pooltime endpoint. */
    val pooled: Boolean = false,
    /** The configured folder isn't there. */
    val missing: Boolean = false,
    @SerialName("claude_version") val claudeVersion: String? = null,
    val commands: List<CommandInfo> = emptyList(),
    /** Its settings' `model` (`opus`), when set; null otherwise and from older agents. */
    @SerialName("default_model") val defaultModel: String? = null,
)

/** A TCP port a session's processes listen on, reachable on its machine's loopback. */
@Serializable
data class PortInfo(
    val port: Int = 0,
    /** The listening executable's name (`node`). */
    val process: String = "",
)

/** `POST /fleet/v1/tunnels`: one tunnel (one TCP connection) to [port] on [machine]. */
@Serializable
data class TunnelRequest(
    val machine: String,
    val port: Int,
    @SerialName("session_id") val sessionId: String? = null,
    @SerialName("any_port") val anyPort: Boolean = false,
)

/** Connect `/fleet/v1/tunnels/{id}/view` within [expiresIn] seconds; single use. */
@Serializable
data class TunnelGrant(val id: String = "", @SerialName("expires_in") val expiresIn: Long = 0)

@Serializable
data class MachineInfo(
    val name: String = "",
    val host: String = "",
    val user: String = "",
    val ssh: String? = null,
    @SerialName("claude_cmd") val claudeCmd: String? = null,
    @SerialName("cc_version") val ccVersion: String? = null,
    val online: Boolean = false,
    val repos: List<Repo> = emptyList(),
    val load: Load = Load(),
    val capabilities: List<String> = emptyList(),
    val resources: Resources = Resources(),
    @SerialName("pooltime_version") val pooltimeVersion: String? = null,
    /** The profiles its agent serves, the default first; empty from older agents and servers. */
    val profiles: List<ProfileInfo> = emptyList(),
    /** `heavy` or `light` (placement keeps sessions that build off light machines); null from older agents. */
    val role: String? = null,
    /** How many weighted sessions it takes before it counts as busy; null from older agents. */
    val capacity: Int? = null,
    /** `local` (where the owner works) or `remote`; null from older agents and machines that never set it. */
    val location: String? = null,
    /** What came of its last restart, while that is worth a look; null from older agents. */
    val restart: RestartResult? = null,
)

/** What a machine's last restart came to for the sessions it cut off. */
@Serializable
data class RestartResult(
    /** When the machine was back (Unix ms). */
    val at: Long = 0,
    /** The machine itself went down; false: only its sessions' processes ended. */
    val rebooted: Boolean = false,
    /** For how long it was down, where that is known. */
    @SerialName("down_ms") val downMs: Long? = null,
    val resumed: Int = 0,
    @SerialName("to_come") val toCome: Int = 0,
    /** Those with nothing to go on with: idle, finished or stopped. */
    val others: Int = 0,
    val failed: List<NotResumed> = emptyList(),
)

/** A session that did not resume after a restart. */
@Serializable
data class NotResumed(
    @SerialName("session_id") val sessionId: String = "",
    val name: String = "",
    /** What it was at: `in a turn`. */
    val was: String = "",
    /** `its folder is gone` */
    val why: String = "",
    /** What its user can do: `remove it`; null: nothing here, and it doesn't open. */
    val next: String? = null,
)

/** Where a machine is ([MachineInfo.location]); `@remote` and `@local` in a request name one. */
object MachineLocation {
    const val LOCAL = "local"
    const val REMOTE = "remote"

    /** The locations a request may name, in the order they are offered. */
    val ALL = listOf(REMOTE, LOCAL)
}

/** Its location: unset or any value but `local` (a newer agent's) is `remote`. */
val MachineInfo.effectiveLocation: String
    get() = if (location == MachineLocation.LOCAL) MachineLocation.LOCAL else MachineLocation.REMOTE

@Serializable
data class Snapshot(
    val machines: List<MachineInfo> = emptyList(),
    val sessions: List<FleetSession> = emptyList(),
    /** What the server itself can do ([ServerCapability]); empty from older servers. */
    @SerialName("server_capabilities") val serverCapabilities: List<String> = emptyList(),
    /**
     * Sessions of machines that went offline (or are back but have not listed them again yet),
     * kept for a while: never also in [sessions], and nothing can be sent to them. The same id
     * moves to [sessions] once its machine lists it again. Empty from older servers.
     */
    @SerialName("offline_sessions") val offlineSessions: List<FleetSession> = emptyList(),
    /** The owner is active at a pooltime view (it reported input lately): the app posts no local notification. */
    @SerialName("owner_active") val ownerActive: Boolean = false,
    /** Where a session that names no machine starts: `remote`, `local` or `any`; null from older servers (any machine). */
    @SerialName("start_on") val startOn: String? = null,
    /** The update that failed, while it holds the other machines back; null from older servers. */
    @SerialName("update_problem") val updateProblem: UpdateProblem? = null,
)

/** An update that failed on a machine (`proto::UpdateProblem`), in the server's words. */
@Serializable
data class UpdateProblem(
    val machine: String = "",
    val version: String = "",
    /** It went away in its update and has not been back. */
    val offline: Boolean = false,
    val title: String = "",
    val body: String = "",
)

/** Capability names a server lists in [Snapshot.serverCapabilities] (`proto::server_capability`). */
object ServerCapability {
    const val PEEK_WROTE = "peek_wrote"
    /** Keeps sessions' automated tags (`/fleet/v1/sessions/{id}/automated`). */
    const val AUTOMATED = "automated"

    /** Pairs port tunnels (`/fleet/v1/tunnels`). */
    const val TUNNEL = "tunnel"

    /** Lists and sets project weights (`/fleet/v1/weights`). */
    const val WEIGHTS = "weights"

    /** Moves sessions between machines (`/fleet/v1/sessions/{id}/move`, `/fleet/v1/moves`). */
    const val MOVE = "move"

    /** Starts sessions with no project (a dispatch's `folder`); an older server fails to place them. */
    const val HOME_FOLDER = "home_folder"

    /** Changes a session's model and effort (`/fleet/v1/sessions/{id}/model`) and forwards a dispatch's `effort`. */
    const val SESSION_MODEL = "session_model"

    /** Has views allow or deny a session's permission prompt ([Capability.PROMPT_ANSWERS]). */
    const val PROMPT_ANSWERS = Capability.PROMPT_ANSWERS

    /** Keeps the assistants' lists (`/fleet/v1/lists`). */
    const val LISTS = "lists"

    /**
     * Pushes one alert for what waits at an assistant, and holds it while the app says that it is open on its screen
     * (`POST /fleet/v1/presence` with `app`; an older one takes that for a view). Not from a server without push.
     */
    const val APP_PRESENCE = "app_presence"

    /** Sets assistants up, and says what is missing for one (`/fleet/v1/assistants/check`). */
    const val ASSISTANT_CHECK = "assistant_check"
}

/** An image sent with a new session's prompt or a reply; `[Image #id]` in the text refers to it. */
@Serializable
data class PastedImage(val id: Int, val ext: String, val data: String)

@Serializable
data class CommandResult(
    val ok: Boolean = false,
    val error: String? = null,
    @SerialName("job_id") val jobId: String? = null,
    @SerialName("session_id") val sessionId: String? = null,
    /** A rewind's answer ([RewindOutcome]). */
    val rewind: RewindOutcome? = null,
    /** A model change's answer: `applied`, `next_start` or `after_turn` ([ModelChange]). */
    @SerialName("model_change") val modelChange: String? = null,
    val peek: Peek? = null,
)

/** An answer to a question on an assistant's list (`routes::lists::Answers`). */
@Serializable
data class ListAnswerRequest(val shown: JsonObject, val picked: Int? = null, val words: String? = null)

/** Something its owner says to an assistant (`routes::lists::Say`). */
@Serializable
data class ListMessageRequest(val text: String, @SerialName("send_id") val sendId: String, /** The request it is about (`R12`). */ val about: String? = null)

/** What a change of a list answers: where the list is with it. */
@Serializable
data class ListChanged(val rev: Long = 0)

/** What a session shows right now, as far as this app asks for it (`types::Peek`). */
@Serializable
data class Peek(
    val last: LastMessage? = null,
    @SerialName("last_text") val lastText: String? = null,
    /** The dialog it has open. */
    val question: OpenQuestion? = null,
    /** What belongs to each question of [question]. */
    val belongs: List<Belongs> = emptyList(),
    /** The plan that waits, whole. */
    val plan: OpenPlan? = null,
    /** What its last message asks, as its machine reads it; null from older agents and servers. */
    val wrote: PeekWrote? = null,
    /** When its owner last typed to it, answered it in a dialog, or their assistant asked it something (Unix ms). */
    @SerialName("last_user_at") val lastUserAt: Long? = null,
    @SerialName("answered_at") val answeredAt: Long? = null,
    @SerialName("asked_at") val askedAt: Long? = null,
) {
    /** The last time somebody else said something to it. */
    val heardAt: Long? get() = listOfNotNull(lastUserAt, answeredAt, askedAt).maxOrNull()
}

/** A session's last message whole, by the id of its last row in the transcript (`types::LastMessage`). */
@Serializable
data class LastMessage(
    val id: String = "",
    val text: String = "",
    /** What it names and what opens. */
    val shown: List<ShownFile> = emptyList(),
)

/** Something a session linked to, named or made (`types::Shown`). */
@Serializable
data class ShownFile(val label: String = "", val target: String = "")

/** The one message that belongs to a question of a dialog, and what it shows (`types::Belongs`). */
@Serializable
data class Belongs(val said: String = "", val shown: List<ShownFile> = emptyList())

/** A message read for what it asks (`types::PeekWrote`). */
@Serializable
data class PeekWrote(
    val asks: String? = null,
    val line: String? = null,
    val choices: List<String> = emptyList(),
    val rest: String = "",
)

@Serializable
data class CommandOutcome(
    val machine: String = "",
    val result: CommandResult = CommandResult(),
    /** A dispatch's: why the session went to [machine]; null from older servers. */
    val placement: Placement? = null,
)

@Serializable
data class JoinResponse(val token: String, val role: String, val name: String)

@Serializable
data class ErrorBody(val error: String? = null, val code: String? = null)

/** Capability names an agent lists (`proto::capability`). */
object Capability {
    const val DISPATCH = "dispatch"
    const val STOP = "stop"
    const val REMOVE = "remove"
    const val PIN = "pin"
    const val RENAME = "rename"
    const val REPLY = "reply"

    /**
     * Delivers a reply once, however often it is sent with the same `send_id`. Only when the server
     * lists it too ([Snapshot.serverCapabilities]).
     */
    const val REPLY_ONCE = "reply_once"

    /** The server takes `shown` with an answer to a dialog: it goes into exactly that one, or nowhere. */
    const val REPLY_AS_SHOWN = "reply_as_shown"

    /** The machine holds an answer's `shown` against its dialog. */
    const val SHOWN_ANSWERS = "shown_answers"

    /** Takes an answer to what a session asked in its text, while that is the last thing it said. Only where the server lists it too. */
    const val REPLY_AFTER = "reply_after"
    const val PEEK_WROTE = "peek_wrote"
    const val IMAGES = "images"
    const val REWIND = "rewind"
    /** Opens tunnels to the ports its sessions listen on. */
    const val TUNNEL = "tunnel"
    /** Also opens other ports, when asked for one by number. */
    const val TUNNEL_ANY_PORT = "tunnel_any_port"

    /** Serves several Claude Code profiles: sessions carry one, a dispatch can name one. */
    const val PROFILES = "profiles"

    /**
     * Takes files uploaded from a view into a session's folder. A machine lists it, and so does the
     * server in [Snapshot.serverCapabilities]: a view offers uploads only when both do.
     */
    const val UPLOADS = "uploads"

    /** Moves its sessions to other machines and takes sessions moved to it. */
    const val MOVE = "move"

    /**
     * Starts a session with no project, in a new folder of its own (deleted a week after the
     * session finishes): a dispatch with `folder`.
     */
    const val HOME_FOLDER = "home_folder"

    /**
     * Reports a session's model and effort ([FleetSession.modelInfo]), changes them, and takes a
     * dispatch's `effort`. A view offers the control only when the server lists it too.
     */
    const val SESSION_MODEL = "session_model"

    /**
     * Shows a view a permission prompt with everything that has to be marked in it, and takes its
     * Allow or Deny ([FleetSession.promptHooks]). Only where the server lists it too: with less, a
     * view offers no buttons.
     */
    const val PROMPT_ANSWERS = "prompt_answers_2"
}

/** Where an upload stands on the server (`/fleet/v1/uploads/{id}`). */
@Serializable
enum class UploadState {
    @SerialName("receiving") Receiving,
    @SerialName("fetching") Fetching,
    @SerialName("done") Done,
    @SerialName("failed") Failed,
    Unknown,
}

/** An upload as the server has it: which chunks it holds, and, once the machine has the file, its path. */
@Serializable
data class UploadStatus(
    @SerialName("upload_id") val uploadId: String = "",
    val name: String = "",
    val size: Long = 0,
    val sha256: String = "",
    val mime: String = "",
    @SerialName("chunk_size") val chunkSize: Long = 0,
    /** How many chunks the whole file is. */
    val chunks: Int = 0,
    /** The chunks the server has (indices). */
    val received: List<Int> = emptyList(),
    val state: UploadState = UploadState.Unknown,
    /** Relative to the session's folder (`.pooltime-uploads/clip.mp4`); set once done. */
    val path: String? = null,
    /** Why the machine could not take it; set when failed. */
    val error: String? = null,
)

@Serializable
data class UploadCreate(val name: String, val size: Long, val sha256: String, val mime: String)
