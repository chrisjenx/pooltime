//! Wire types shared by the fleet server, agents and views (JSON, snake_case).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::config::{Care, Level};
use crate::fleet::asking::asking;

pub const PROTOCOL_VERSION: u32 = 1;

/// Header every fleet request carries, with the protocol version as value.
pub const VERSION_HEADER: &str = "x-pooltime-fleet";

/// Header a server that tracks acked commands sets on its `GET commands` answers. Without it
/// (an older server) commands are handed out once and never again, so an agent need not dedup.
pub const ACKS_HEADER: &str = "x-pooltime-fleet-acks";

/// Where a machine sends its Claude Code's inference for the pool the server runs in:
/// `<INFERENCE_PATH>/v1/messages` and so on (machine tokens only). See
/// [`crate::fleet::agent::inference`]. Outside the protocol version check: this route and
/// [`CLIENT_AUTH_HEADER`] must stay as they are across protocol versions.
pub const INFERENCE_PATH: &str = "/fleet/v1/inference";

/// On an inference relay call: the `Authorization` Claude Code sent (its pool key), moved aside so
/// `Authorization` can carry the machine's fleet token. The server puts it back before the pool
/// sees the request.
pub const CLIENT_AUTH_HEADER: &str = "x-pooltime-client-authorization";

/// Capability name an agent lists for each command kind it can run.
pub mod capability {
    pub const DISPATCH: &str = "dispatch";
    pub const STOP: &str = "stop";
    pub const REMOVE: &str = "remove";
    pub const PIN: &str = "pin";
    pub const RENAME: &str = "rename";
    pub const ORDER: &str = "order";
    pub const REPLY: &str = "reply";
    pub const FILES: &str = "files";
    /// Takes images pasted into a new session's prompt or a reply ([`super::PastedImage`]).
    pub const IMAGES: &str = "images";
    /// Answers [`super::Command::Peek`]: a session's open question, latest text and tool calls.
    pub const PEEK: &str = "peek";
    /// Starts sessions on a given model ([`super::Command::Dispatch`]'s `model`); an agent
    /// without it would start them on its default model, so it is not sent one.
    pub const MODEL: &str = "model";
    /// Answers [`super::Command::Transcript`] and [`super::Command::TranscriptWatch`].
    pub const TRANSCRIPT: &str = "transcript";
    /// Pages a transcript from a given time ([`super::Command::Transcript`]'s `at`); an agent
    /// without it would send the newest page, so it is not asked.
    pub const TRANSCRIPT_AT: &str = "transcript_at";
    /// Answers [`super::Command::ListFiles`].
    pub const LIST_FILES: &str = "list_files";
    /// Answers [`super::Command::Rewind`] and [`super::Command::RewindPoints`].
    pub const REWIND: &str = "rewind";
    /// Serves several Claude Code profiles: sessions carry [`super::SessionInfo::profile`] and
    /// [`super::Command::Dispatch`] takes a `profile`.
    pub const PROFILES: &str = "profiles";
    /// Answers [`super::Command::Judge`] and [`super::Command::Compare`]: a read-only model run
    /// over one session's stall.
    pub const JUDGE: &str = "judge";
    /// Its judge writes what is going on as separate facts ([`super::ItemBrief`]'s `facts`).
    pub const JUDGE_FACTS: &str = "judge_facts";
    /// Its judge says whether the question it is told of ([`super::Command::Judge`]'s `earlier`)
    /// still stands ([`super::JudgeVerdict::earlier_stands`]).
    pub const JUDGE_EARLIER: &str = "judge_earlier";
    /// Its judge writes a decision as a question dialog ([`super::ItemBrief`]'s `dialog`).
    pub const JUDGE_DIALOG: &str = "judge_dialog";
    /// Answers [`super::Command::Summarise`]: two lines on where a project stands.
    pub const SUMMARISE: &str = "summarise";
    /// Opens tunnels to the loopback ports its sessions listen on ([`super::Command::OpenTunnel`]);
    /// its sessions list [`super::SessionInfo::ports`].
    pub const TUNNEL: &str = "tunnel";
    /// Also opens tunnels to ports no session owns, when a view asks for one explicitly
    /// (`[tunnel] any_port = true` in its `agent.toml`).
    pub const TUNNEL_ANY_PORT: &str = "tunnel_any_port";
    /// Fetches files a view uploaded into a session's folder ([`super::Command::FetchUpload`]).
    pub const UPLOADS: &str = "uploads";
    /// Clones a GitHub project it has no copy of before starting a session in it
    /// ([`super::Command::Dispatch`]'s `clone`).
    pub const CLONE: &str = "clone";
    /// Exports its live sessions as peers ([`super::MachineReport::peers`]) and shows other
    /// machines' as stand-ins ([`super::Command::Peers`]); also relays messages to them
    /// ([`super::Command::PeerDeliver`]).
    pub const PEERS: &str = "peers";
    /// Accepts [`super::Command::PeerDeliver`] for its own sessions.
    pub const PEERS_INBOUND: &str = "peers_inbound";
    /// Starts sessions on request of a peer on another machine.
    pub const PEERS_STARTS: &str = "peers_starts";
    /// Opens `claude attach` for a session in a PTY and relays it to a view through the server
    /// ([`super::Command::OpenAttach`]).
    pub const ATTACH: &str = "attach";
    /// Moves a session to another machine ([`super::Command::MoveStart`] and the commands after
    /// it); only listed on a Claude Code version the move is tested with.
    pub const MOVE: &str = "move";
    /// A moved session's files go straight from the source to the target with `rsync` over
    /// fleet SSH (through the server's relay, [`SSH`]), only the manifest through the server as
    /// a pack; the whole pack stays the fallback. Listed when `[shell]` is on and `rsync` and
    /// `ssh` are installed. A source is asked to ([`super::Command::MoveStart`]'s `rsync`) only
    /// when both ends list it and the target takes shells from the source.
    pub const MOVE_RSYNC: &str = "move_rsync";
    /// Checks a move before the session is told anything ([`super::Command::MoveSurvey`] on
    /// the source, [`super::Command::MoveCheck`] on the target). The server moves a session
    /// only between machines listing it, [`MOVE_TREE`] and [`MOVE_GIT_SSH`]; it refuses any
    /// other move, saying which machine needs a newer pooltime. Still listed for older servers.
    pub const MOVE_CHECK: &str = "move_check";
    /// Closes its record of a move it took a session in (`running` to `done`) once the server
    /// confirms the session runs there ([`super::Command::MoveFinish`] to the target); older
    /// agents leave it at `running`.
    pub const MOVE_CLOSE: &str = "move_close";
    /// Moves a session's whole work tree (tracked, untracked and ignored files) minus build
    /// output, secrets and links, checks it against the source's file list and tree hash before
    /// the switch, and asks the session to clean its build output first; the source removes the
    /// verified worktree with `git worktree remove` ([`super::Command::MoveStart`]'s `tree`).
    /// Required on both ends ([`MOVE_CHECK`]).
    pub const MOVE_TREE: &str = "move_tree";
    /// A moved session's commits go between the machines with git over fleet SSH: the target
    /// fetches them from the source's repo, else the source pushes them into the target's,
    /// else they go through the git remote (a temporary branch `pooltime/move/<move id>`,
    /// commits only); the pack then carries only the uncommitted work. The source pins the
    /// session's commit in `refs/pooltime/moving/<session>/<move>` for it, and the pack carries
    /// the commits' bundle as one more way ([`super::Command::MoveStart`]'s `git`). Required on
    /// both ends ([`MOVE_CHECK`]).
    pub const MOVE_GIT_SSH: &str = "move_git_ssh";
    /// Moves the conversation a session runs now, whatever its id (a `/clear`, a resume or a
    /// compaction changes it); an agent without it can send the one the session began with
    /// instead, without knowing. Required of the source only: any target takes the pack, which
    /// names the conversation by the session's first id.
    pub const MOVE_RESUMED: &str = "move_resumed";
    /// Starts a session with no project in a folder of its own ([`super::Command::Dispatch`]'s
    /// `folder`), cleaned up after the session is done with it.
    pub const HOME_FOLDER: &str = "home_folder";
    /// Changes a session's model and effort ([`super::Command::SetModel`]), reports
    /// [`super::SessionInfo::model_info`] and takes a dispatch's `effort`.
    pub const SESSION_MODEL: &str = "session_model";
    /// Sends a session's requests on another model and effort without a restart
    /// ([`super::Command::Tune`]) and reports [`super::ModelInfo::tuned`].
    pub const TUNE: &str = "tune";
    /// Respawns sessions on the installed Claude Code ([`super::Command::Respawn`]) and reports
    /// [`super::SessionInfo::claude`].
    pub const RESPAWN: &str = "respawn";
    /// Removes a session only while it is finished ([`super::Command::RemoveFinished`]).
    pub const REMOVE_FINISHED: &str = "remove_finished";
    /// Takes an answer to each question of a dialog ([`super::Command::Answer`]) where Claude
    /// Code's hook waits beside it ([`super::SessionInfo::dialog_hook`]); listed while the agent
    /// listens for the hooks.
    pub const DIALOG_ANSWERS: &str = "dialog_answers";
    /// Takes Allow or Deny for a permission prompt ([`super::Command::AnswerPrompt`]) where Claude
    /// Code's hook waits beside it ([`super::SessionInfo::prompt_hooks`]), and says what it asks
    /// ([`super::Command::Prompts`]); listed while the agent listens for the hooks. (1.77's
    /// `prompt_answers` had no words for a no, among others, and no view ever used it.)
    pub const PROMPT_ANSWERS: &str = "prompt_answers_2";
    /// Delivers a reply once however often it is sent ([`super::Command::Reply`]'s `send_id`),
    /// also over a restart of the agent and a move of the session.
    pub const REPLY_ONCE: &str = "reply_once";
    /// Runs an SSH server for shells another fleet machine or the admin view opens through the
    /// fleet server ([`super::Command::OpenShell`], `pooltime ssh`); listed unless the owner set
    /// `[shell] enabled = false`. A machine asking for a shell must list it too.
    pub const SSH: &str = "ssh";
    /// Names older agents list for `fleet_fetch` and `fleet_show_app`, removed now that
    /// `pooltime ssh` (scp, rsync, `ssh <machine> adb …`) does both. Never reuse them: an older
    /// agent or server still lists or looks for them.
    pub const RETIRED: [&str; 4] = [
        "actions.fetch",
        "actions.receive",
        "actions.send",
        "actions.show_app",
    ];
}

/// A TCP port a session's processes listen on, reachable on the machine's loopback.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PortInfo {
    pub port: u16,
    /// The listening executable's base name (`node`).
    pub process: String,
}

/// `POST /fleet/v1/tunnels`: a view asks for one tunnel (one TCP connection) to `port` on
/// `machine`. Without `any_port` the port must be listed on one of the machine's sessions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TunnelRequest {
    pub machine: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default)]
    pub any_port: bool,
}

/// The answer to a [`TunnelRequest`]: connect `/fleet/v1/tunnels/{id}/view` within
/// `expires_in` seconds. The id is single-use.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TunnelGrant {
    pub id: String,
    pub expires_in: u64,
}

/// `POST /fleet/v1/attach`: a view asks for one attach stream (a terminal into a session) to
/// `machine`. The answer is a [`TunnelGrant`]: connect `/fleet/v1/attach/{id}/view` within
/// `expires_in` seconds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AttachRequest {
    pub machine: String,
}

/// The largest file a view may upload to a session's machine.
pub const MAX_UPLOAD_BYTES: u64 = 100 << 20;

/// The largest pack a machine may upload when it moves a session to another machine.
pub const MOVE_PACK_MAX: u64 = 200 << 20;

/// The size of each chunk of an upload but the last (a reverse proxy's body limit must allow it).
pub const UPLOAD_CHUNK_BYTES: u64 = 4 << 20;

/// What a view asks for when it starts an upload (`POST /fleet/v1/sessions/{id}/uploads`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UploadRequest {
    pub name: String,
    pub size: u64,
    /// The whole file's SHA-256, lowercase hex.
    pub sha256: String,
    #[serde(default)]
    pub mime: String,
}

/// Where an upload is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UploadState {
    /// Taking chunks.
    Receiving,
    /// Complete and checked; the session's machine is fetching it.
    Fetching,
    /// Complete and checked, waiting for the machine it is for to fetch it (move packs).
    Complete,
    /// In the session's folder at `path`.
    Done,
    /// The machine could not take it (`error`); finishing again retries.
    Failed,
    #[serde(other)]
    Unknown,
}

/// An upload as the server has it: which chunks it holds (for resuming) and, once the machine
/// took it, where it is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UploadStatus {
    pub upload_id: String,
    pub name: String,
    pub size: u64,
    pub sha256: String,
    pub mime: String,
    pub chunk_size: u64,
    /// How many chunks the file is.
    pub chunks: u32,
    /// The indices of the chunks the server holds, ascending.
    pub received: Vec<u32>,
    pub state: UploadState,
    /// Relative to the session's folder; set once done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// An image pasted into a prompt or reply, sent with it. `[Image #id]` in the text refers to it;
/// the agent saves it where the session runs and adds Claude Code's
/// `[Image: source: <path>]` for it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PastedImage {
    pub id: u32,
    /// `png`, `jpg`, `jpeg`, `gif` or `webp`.
    pub ext: String,
    /// The file, base64.
    pub data: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Repo {
    pub name: String,
    pub path: String,
    /// `owner/repo` of its GitHub origin: the same project wherever it is cloned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

impl Repo {
    /// Whether `key` (a repo name, or a GitHub project in any case: agents report it in lower
    /// case, `git remote get-url` as it was typed) means this repo.
    pub fn is(&self, key: &str) -> bool {
        self.name == key
            || self
                .project
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case(key))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Load {
    pub cores: u32,
    pub load1: Option<f64>,
    /// Available memory as a 0-1 fraction: not used by apps, wired or compressed (cached files
    /// count as available, as in Linux's `MemAvailable`).
    pub mem_free: Option<f64>,
    pub swap_used_mb: Option<f64>,
    /// Output of the operator's custom probe command.
    pub custom: Option<f64>,
    /// The machine is short of memory right now: macOS' memory pressure level is warn or
    /// critical, or Linux PSI `some avg10` is over 10. `None` when unknown (older agents).
    /// Unlike used swap, which macOS keeps long after the pressure ends, this clears at once.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mem_pressure: Option<bool>,
    /// What the processor and memory go to; `None` from older agents, `secs` 0 until the first
    /// samples are in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
}

/// What uses a machine, averaged over the last `secs` seconds.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Usage {
    /// Cores in use, every user's processes counted.
    pub cores: f64,
    pub secs: u32,
    /// The part of `cores` no group holds: the system, and small groups.
    pub other_cores: f64,
    /// The most cores first.
    pub groups: Vec<UsageGroup>,
}

/// Processes that belong together: one emulator, a worktree's build daemon, a session's shells.
/// Names only, never a command line.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageGroup {
    /// `emulator`, `gradle daemon`, …, or the program's name.
    pub kind: String,
    /// The emulator's or simulator's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// A simulator's device id, which `simctl` takes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// The id of the session that started it, listed or not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Other sessions that used it, by id: known for simulators.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shared_with: Vec<String>,
    pub cores: f64,
    pub mem_bytes: u64,
    pub procs: u32,
    /// The oldest process, and how long it has run.
    pub pid: u32,
    pub age_secs: u64,
    /// None of its sessions is on this machine any more.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub left_behind: bool,
    /// It still runs under a Claude Code process; the agent's own note, never sent.
    #[serde(skip)]
    pub attached: bool,
    /// Something wasteful about how it runs, and what to do, in words.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// What a machine is for: placement keeps sessions that build off `light` machines (little memory)
/// while a `heavy` one (a desktop or mini) can take them, and sends light sessions and projects
/// to a `light` one with room. An older agent, or an unknown role, is `heavy`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MachineRole {
    Light,
    #[default]
    #[serde(other)]
    Heavy,
}

impl MachineRole {
    pub fn as_str(self) -> &'static str {
        match self {
            MachineRole::Heavy => "heavy",
            MachineRole::Light => "light",
        }
    }
}

/// Where a machine sits relative to the person using it: `local` is the one they work at (a
/// laptop), `remote` one they reach over the network (a mini). An older agent, a machine that
/// never set it, or an unknown value is `remote`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MachineLocation {
    Local,
    #[default]
    #[serde(other)]
    Remote,
}

impl MachineLocation {
    pub fn as_str(self) -> &'static str {
        match self {
            MachineLocation::Local => "local",
            MachineLocation::Remote => "remote",
        }
    }
}

/// Where a new session goes when nobody says (`[fleet] start_on`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartOn {
    /// A machine the owner reaches over the network, while one can take it.
    #[default]
    Remote,
    /// A machine the owner works at, while one can take it.
    Local,
    /// Whichever machine the placement rules pick.
    Any,
}

impl StartOn {
    pub const ALL: [StartOn; 3] = [StartOn::Remote, StartOn::Local, StartOn::Any];

    pub fn as_str(self) -> &'static str {
        match self {
            StartOn::Remote => "remote",
            StartOn::Local => "local",
            StartOn::Any => "any",
        }
    }

    /// `remote`, `local` or `any`, with or without the `@`, any case.
    pub fn parse(s: &str) -> Result<StartOn, String> {
        let w = s.trim();
        let w = w.strip_prefix('@').unwrap_or(w);
        StartOn::ALL
            .into_iter()
            .find(|o| o.as_str().eq_ignore_ascii_case(w))
            .ok_or_else(|| format!("unknown place {s:?}: use remote, local or any"))
    }

    /// The location it prefers; none for [`StartOn::Any`].
    pub fn location(self) -> Option<MachineLocation> {
        match self {
            StartOn::Remote => Some(MachineLocation::Remote),
            StartOn::Local => Some(MachineLocation::Local),
            StartOn::Any => None,
        }
    }

    pub fn is_default(&self) -> bool {
        *self == StartOn::default()
    }
}

/// The location a report stands for: unset is `remote`.
pub fn effective_location(r: &MachineReport) -> MachineLocation {
    resolve_location(r.location)
}

/// The one rule for an untagged machine, for reports and for the rows a view shows: unset is
/// `remote`.
fn resolve_location(location: Option<MachineLocation>) -> MachineLocation {
    location.unwrap_or_default()
}

impl MachineInfo {
    /// The location this machine stands for: unset is `remote` (as [`effective_location`]).
    pub fn effective_location(&self) -> MachineLocation {
        resolve_location(self.location)
    }
}

/// Disk, memory and worktree state of a machine, plus what the agent's cleanup removed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Resources {
    /// Volume holding the agent's home.
    pub disk_free_bytes: Option<u64>,
    pub disk_total_bytes: Option<u64>,
    pub mem_total_bytes: Option<u64>,
    pub worktrees: Vec<WorktreeInfo>,
    /// Most recent first, at most 20.
    pub cleaned: Vec<Cleanup>,
    /// Sum of the sizes of the worktrees the cleanup policy would remove.
    pub reclaimable_bytes: Option<u64>,
    /// What takes the disk's space, largest first; empty until measured, and from older agents.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub disk_use: Vec<DiskUse>,
    /// Slash commands and skills installed here (user, plugin, and per repo).
    pub commands: Vec<CommandInfo>,
    /// Claude Code files shared with the other machines; `None` when sharing is off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share: Option<ShareStatus>,
    /// Whether this machine has the fleet's Bitwarden login (`pooltime secrets`, macOS only);
    /// `None` off macOS and from older agents. Never a value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secrets_login: Option<SecretsLoginStatus>,
}

/// The space one tool's files take ([`Resources::disk_use`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiskUse {
    /// `Gradle`, `Android emulators`, `Worktrees`, ...
    pub name: String,
    pub bytes: u64,
    /// The cleanup removes old ones by itself.
    pub trimmed: bool,
}

/// Where a machine's Bitwarden login for `pooltime secrets` comes from (`docs/secrets.md`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretsLoginStatus {
    /// `fleet` (the fleet server's login, saved here by the agent), `own` (one typed here with
    /// `pooltime secrets setup`) or `none`. A string, so a newer agent's word never fails an
    /// older server's report.
    pub state: String,
    /// The machine takes the fleet server's login (macOS, not `light`, unless
    /// `[secrets] fleet_login` says otherwise).
    pub takes: bool,
    /// What keeps it from having the fleet's login, in words (never a value).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// Something to know that isn't a fault (the server has no login yet), in words.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The fleet server has a login that differs from the one here, not saved yet.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
}

/// How this machine's side of the shared Claude Code files stands.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShareStatus {
    pub dir: String,
    pub seed: bool,
    /// The shared folder is mounted.
    pub online: bool,
    /// Folders linked into the share.
    pub linked: u32,
    /// Files copied either way on the last pass.
    pub synced: u32,
    /// Files changed on two machines at once; the other copy is kept in the share.
    pub conflicts: Vec<String>,
    pub problems: Vec<String>,
    pub error: Option<String>,
    /// Synced through the fleet server rather than a mounted folder (`dir` is then empty).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub server: bool,
    /// Files kept in step through the fleet server.
    #[serde(skip_serializing_if = "is_zero")]
    pub files: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// A `/command` or skill a new session on this machine could be started with.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandInfo {
    pub name: String,
    /// `command` or `skill`.
    pub kind: String,
    pub description: String,
    /// The repo it belongs to; `None` for user and plugin ones.
    pub repo: Option<String>,
}

/// A linked git worktree of one of the agent's repos.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorktreeInfo {
    pub repo: String,
    pub path: String,
    pub branch: Option<String>,
    pub bytes: Option<u64>,
    pub merged: bool,
    pub dirty: bool,
    pub unpushed: bool,
    pub in_use: bool,
    pub idle_secs: Option<u64>,
    pub removable: bool,
    /// What it holds that keeps it for good, when no session has it any more and nobody changed
    /// anything in it for a day (`uncommitted changes`, …). Empty for any other, and from older
    /// agents.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub abandoned: Vec<String>,
    /// Of an abandoned one: `owner/repo` of its GitHub checkout.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Of an abandoned one: when something in it last changed (Unix milliseconds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed_at: Option<u64>,
}

/// Something the agent's cleanup removed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cleanup {
    /// Unix milliseconds.
    pub at: u64,
    pub path: String,
    pub bytes: u64,
    pub reason: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Working,
    Blocked,
    Done,
    Failed,
    Stopped,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Busy,
    Waiting,
    Idle,
    #[serde(other)]
    Unknown,
}

/// What a session is really doing, which Claude Code's `state` does not say: a session it calls
/// working may be running a turn, waiting on background work it started, parked until a
/// scheduled wake-up, or doing nothing at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    /// Running a turn (or wrote to its transcript moments ago).
    Active,
    /// No turn running, but subagents, background shells or other tasks it started are.
    Background,
    /// Nothing running; only a scheduled wake-up (cron, loop) is pending.
    Scheduled,
    /// Claude Code says working, but nothing runs, nothing is scheduled and the transcript is
    /// quiet.
    Idle,
    /// Claude Code says working, but its turn keeps failing to reach the model API (it is
    /// retrying, with no output for a while). Clears once output resumes.
    Stalled,
    #[serde(other)]
    Unknown,
}

/// The agent's reading of a session's activity ([`ActivityKind`]), with words for the list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Activity {
    pub kind: ActivityKind,
    /// Why, in a few words: `waiting on 2 subagents`, `next wake-up daily 08:17`, `idle`.
    pub label: String,
    /// The schedule of its latest wake-up as a cron expression, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wake: Option<String>,
    /// Unix milliseconds its transcript was last written; only set when not active (so the
    /// report stays unchanged while a turn writes).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<u64>,
    /// The agent's own note that a wake-up is pending, so the schedule can be named once the
    /// transcript is read. Not sent.
    #[serde(skip)]
    pub wake_pending: bool,
}

impl Default for Activity {
    fn default() -> Self {
        Activity {
            kind: ActivityKind::Unknown,
            label: String::new(),
            wake: None,
            since: None,
            wake_pending: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PrBadge {
    pub number: u64,
    pub url: String,
    pub state: String,
}

/// A pull request linked from a session's transcript, with status from the machine's PR cache.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrInfo {
    pub number: u64,
    pub url: String,
    pub title: String,
    /// `open`, `merged`, `closed`, `draft`, or empty when unknown.
    pub state: String,
    pub checks_passed: u32,
    pub checks_failed: u32,
    pub checks_pending: u32,
    /// Why `title` and `state` are unknown when looking them up failed (`gh not signed in`,
    /// `rate limited`, `not found`…); empty otherwise, including while a lookup is pending.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub lookup_error: String,
}

/// One Claude Code session on one machine. `session_id` is the identity; `job_id` is only valid
/// on the machine that reports it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionInfo {
    pub session_id: String,
    /// Other ids the session answers to: the transcript it runs now when that isn't
    /// `session_id` (what `$CLAUDE_CODE_SESSION_ID` says in it), and those it ran before a move.
    /// Empty from older agents.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub other_ids: Vec<String>,
    pub job_id: String,
    pub name: String,
    /// Where the session runs now (a worktree, say).
    pub cwd: String,
    /// The folder the session was started in, which the folder view groups by.
    pub project_dir: String,
    /// The same project on every machine: `owner/repo[/subfolder]` of a GitHub checkout, else
    /// `project_dir` under the home directory as `~/…`. Empty from older agents.
    pub project: String,
    pub kind: String,
    /// Claude Code's state, except that a cron or loop session it calls blocked between ticks
    /// (idle, only a wake-up pending) is reported `done`: it is scheduled, not waiting for you.
    pub state: SessionState,
    pub status: Option<SessionStatus>,
    pub waiting_for: Option<String>,
    /// Unix milliseconds.
    pub started_at: Option<u64>,
    pub detail: Option<String>,
    pub needs: Option<String>,
    pub pr: Option<PrBadge>,
    /// Newest first.
    pub prs: Vec<PrInfo>,
    /// Unix milliseconds the session was created (survives respawns, unlike `started_at`).
    pub created_at: Option<u64>,
    pub pinned: bool,
    /// Position among the pinned sessions (0 = first); only set for those. From an agent, in its
    /// machine's own pin list; from a server with [`server_capability::PIN_ORDER`], in the
    /// fleet's.
    pub pin_order: Option<u32>,
    /// Claude Code's `stateOrder` stamp: higher lists first inside a group, none lists first.
    pub order: Option<u64>,
    /// Unix milliseconds the session last finished (done, failed or stopped); only set then.
    pub finished_at: Option<u64>,
    pub color: Option<String>,
    pub worktree_branch: Option<String>,
    /// Claude Code's internal job file was missing or unreadable; only documented fields are set.
    pub degraded: bool,
    /// What the session is really doing; `None` from older agents, and for sessions that need
    /// input or have finished (unless a wake-up is scheduled).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity: Option<Activity>,
    /// The `client_ref` of the dispatch that started this session, for a while after it
    /// started, so the view that asked can swap its placeholder row for this one exactly.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_ref: Option<String>,
    /// The Claude Code profile the session belongs to (its settings dir's id: `claude-work`,
    /// `default`). `None` from older agents.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The profile's display name ("Work").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_label: Option<String>,
    /// The command a view runs to attach to this session, in its own profile.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attach_cmd: Option<String>,
    /// Loopback ports the session's processes listen on (agents with [`capability::TUNNEL`]).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ports: Vec<PortInfo>,
    /// The move this session is part of, while one runs (agents with [`capability::MOVE`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moving: Option<Moving>,
    /// The machine this session was moved here from, once the move finished.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moved_from: Option<String>,
    /// Who sent the session's newest prompt: `peer` (a message from another machine's session)
    /// or `human`. The push watcher latches it when a turn starts, so a message landing mid-turn
    /// does not change who started it. `None` from older agents, and when unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_origin: Option<String>,
    /// Size of the session's own no-project folder ([`Command::Dispatch`]'s `folder`), when it
    /// runs in one and it has been measured. `None` for sessions in a repo.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder_bytes: Option<u64>,
    /// What the agent's cleanup did to the session's folder after it finished
    /// (`worktree removed (PR #12 merged)`); `None` while nothing was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cleaned: Option<String>,
    /// The model and effort the session answers with and restarts with (agents with
    /// [`capability::SESSION_MODEL`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_info: Option<ModelInfo>,
    /// The Claude Code the running session is on (agents with [`capability::RESPAWN`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claude: Option<ClaudeInfo>,
    /// Set on a session tagged automated (started by a schedule or another session, not by the
    /// owner). The server's to say: what an agent reports here is ignored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub automated: Option<Automated>,
    /// The dialog (the id of its call) that a hook waits beside, to answer it question by
    /// question ([`Command::Answer`]). `None`: no hook waits, or an older agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dialog_hook: Option<String>,
    /// The permission prompts that a hook waits beside, to allow or deny them
    /// ([`Command::AnswerPrompt`]), the oldest first: their ids alone. What they ask only a view is
    /// told, when it asks ([`Command::Prompts`]).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub prompt_hooks: Vec<String>,
    /// The board of questions the session published for its owner. `None`: it has none, or an
    /// older agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub board: Option<SessionBoard>,
    /// The question dialog it waits at, by the id of its call, where its transcript shows exactly
    /// one open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dialog: Option<String>,
    /// Several question dialogs of it are open: which of them it waits at, nobody
    /// knows. A hook may still wait beside one ([`SessionInfo::dialog_hook`]).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dialogs: bool,
    /// What that one dialog asks, in its own words: Claude Code's line in `needs` has the options
    /// too, and one question only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asked: Option<Asked>,
    /// That dialog in full, only where the session's transcript doesn't have it (so no view finds it
    /// there): from Claude Code's job file, which has no headers and doesn't say which question takes
    /// several, or from the hook that waits beside it, which has both. `dialog` is its id. It takes an
    /// answer where a hook waits, or as the one text of a single question; else only in the session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<pooltime_plugin::OpenQuestion>,
    /// What a finished session came to, in the line Claude Code sums it up in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    /// `blocked` only by Claude Code's reading of its text, while its own live board says what it
    /// asks: no wait, so go by its activity. Set by the server, for views.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub guessed: bool,
    /// Another session has what this one waits for on its board, or may put it there soon
    /// ([`With::pending`]): it doesn't need its owner for that itself. The server's to say: what an
    /// agent reports here is ignored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub with: Option<With>,
    /// What the session needs from its owner, though it may still be working. The server's to
    /// say: what an agent reports here is ignored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_you: Option<NeedsYou>,
    /// What the session last told its owner, until it has something newer. The server's to say:
    /// what an agent reports here is ignored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub news: Option<SessionNews>,
    /// The session's background shells that wait on its owner. The agent's to say, for the
    /// server to make [`SessionInfo::needs_you`] of; not sent on to views.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shell_waits: Vec<ShellWait>,
    /// No turn runs, and nothing is pending but one background shell, whatever that does: a flag
    /// of the session's agent blocks it then. As with `shell_waits`, not sent on to views.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub only_shell: bool,
    /// Whether it set a schedule or wake-up that it hasn't cancelled (one that fired already may
    /// count), also while it sleeps, when its `activity` can't tell. `None`: not known, or an older
    /// agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled: Option<bool>,
    /// The session's Claude Code process, when running: the agent matches listeners against
    /// it. Not sent.
    #[serde(skip)]
    pub pid: Option<u32>,
    /// Its running shells, which the agent makes [`SessionInfo::shell_waits`] of. Not sent.
    #[serde(skip)]
    pub background: crate::fleet::claude::state::Background,
    /// Fields from a newer agent this build doesn't know; kept so a server passes them through.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// The answer to a [`Command::RemoveFinished`] for a session at work again.
pub const NOT_FINISHED: &str = "the session is not finished any more";

impl SessionInfo {
    /// Whether `id` is one of the session's ids.
    pub fn is(&self, id: &str) -> bool {
        self.session_id == id || self.other_ids.iter().any(|o| o == id)
    }

    /// Done or stopped (not failed), with nothing running, scheduled or asked.
    pub fn finished(&self) -> bool {
        matches!(self.state, SessionState::Done | SessionState::Stopped)
            && !matches!(
                self.status,
                Some(SessionStatus::Busy | SessionStatus::Waiting)
            )
            && self.needs.is_none()
            && !self.activity.as_ref().is_some_and(|a| {
                matches!(
                    a.kind,
                    ActivityKind::Active | ActivityKind::Background | ActivityKind::Scheduled
                )
            })
    }
}

impl Default for SessionInfo {
    fn default() -> Self {
        SessionInfo {
            session_id: String::new(),
            other_ids: Vec::new(),
            job_id: String::new(),
            name: String::new(),
            cwd: String::new(),
            project_dir: String::new(),
            project: String::new(),
            kind: String::new(),
            state: SessionState::Unknown,
            status: None,
            waiting_for: None,
            started_at: None,
            detail: None,
            needs: None,
            pr: None,
            prs: Vec::new(),
            created_at: None,
            pinned: false,
            pin_order: None,
            order: None,
            finished_at: None,
            color: None,
            worktree_branch: None,
            degraded: false,
            activity: None,
            client_ref: None,
            profile: None,
            profile_label: None,
            attach_cmd: None,
            ports: Vec::new(),
            moving: None,
            moved_from: None,
            turn_origin: None,
            folder_bytes: None,
            cleaned: None,
            model_info: None,
            claude: None,
            automated: None,
            dialog_hook: None,
            prompt_hooks: Vec::new(),
            board: None,
            dialog: None,
            dialogs: false,
            asked: None,
            question: None,
            result: None,
            guessed: false,
            with: None,
            needs_you: None,
            news: None,
            shell_waits: Vec::new(),
            only_shell: false,
            scheduled: None,
            pid: None,
            background: Default::default(),
            extra: serde_json::Map::new(),
        }
    }
}

/// A question a session has for its owner, and how many more there are with it.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Asked {
    /// The first, at most [`ASKED_MAX`] characters of it.
    pub text: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub more: u32,
}

/// The most characters reported of a question, or of a result.
pub const ASKED_MAX: usize = 1000;

/// Without the question, which is never logged.
impl std::fmt::Debug for Asked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        (f.debug_struct("Asked").field("more", &self.more)).finish_non_exhaustive()
    }
}

/// The board a session published ([`SessionInfo::board`]): what a list shows of it. The questions
/// are in the file, which a view fetches as any file of that session.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionBoard {
    /// On one line; may be empty.
    pub title: String,
    /// Its questions still open.
    pub waiting: u32,
    /// The first of them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asks: Option<String>,
    /// Another one whenever the file's content is (never for a new time alone).
    pub version: String,
    /// The file on the session's machine.
    pub path: String,
    /// It was written lately ([`BOARD_LIVE`]): whoever keeps it is still at it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub live: bool,
    /// The sessions it looks after, while it is live. With `covers`, for the server to make
    /// [`SessionInfo::with`] of; not sent on to views.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub manages: Vec<String>,
    /// The waits of other sessions that it has, while it is live.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub covers: Vec<Cover>,
    /// Fields from a newer agent, passed through as [`SessionInfo::extra`].
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// How long after its last write a board is live.
pub const BOARD_LIVE: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// One wait of another session that a board has ([`SessionBoard::covers`]), named by exactly one
/// of the three.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cover {
    /// Any id the session goes by ([`SessionInfo::is`]).
    pub session: String,
    /// The dialog, by the id of its call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dialog: Option<String>,
    /// The [`start_of`] what the session [`SessionInfo::needs`], for a question in its text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs: Option<String>,
    /// The [`start_of`] what its agent's flag asks for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flag: Option<String>,
}

/// Without what the session asks.
impl std::fmt::Debug for Cover {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cover")
            .field("session", &self.session)
            .field("dialog", &self.dialog)
            .finish_non_exhaustive()
    }
}

/// What a [`Cover`] names a wait by: `text` with its white space squashed, its first 300
/// characters.
pub fn start_of(text: &str) -> String {
    let one = text.split_whitespace().collect::<Vec<_>>().join(" ");
    one.chars().take(300).collect()
}

/// The session whose board has what another one waits for ([`SessionInfo::with`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct With {
    pub name: String,
    pub session: String,
    /// Not on its board yet: a dialog that just came up in a session it looks after.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
}

/// Without the title: a board's text is never logged.
impl std::fmt::Debug for SessionBoard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionBoard")
            .field("waiting", &self.waiting)
            .field("version", &self.version)
            .field("live", &self.live)
            .finish_non_exhaustive()
    }
}

/// An automated session's tag ([`SessionInfo::automated`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Automated {
    /// Where the answer it ended its turn to wait for comes from (`chat`): not removed until
    /// the session clears it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting_on: Option<String>,
    /// Why Claude Code refused to remove it once it had finished; it stays.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kept: Option<String>,
    /// It has had a repeating schedule: never removed, even once the schedule is gone.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub repeats: bool,
}

/// Something only the owner can do that a session waits for ([`SessionInfo::needs_you`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NeedsYou {
    /// One line that starts with a verb (`Plug in your iPhone`), at most 120 characters.
    pub what: String,
    /// The session has nothing else to do meanwhile.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub blocked: bool,
    pub source: FlagSource,
    /// The shell that waits, when `source` is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell_id: Option<String>,
    /// Unix milliseconds.
    pub since: u64,
    /// Its shell has ended ([`ShellWait::ended`]). Not sent.
    #[serde(skip)]
    pub ended: bool,
    /// The owner was told of it, also before this server started, or needs no telling. Not sent.
    #[serde(skip)]
    pub told: bool,
    /// It came up when the agent's flag before it went, and may say the same in other words: not
    /// pushed before then, by when that wait is over. Not sent.
    #[serde(skip)]
    pub not_before: Option<std::time::Instant>,
}

/// News a session's agent told its owner ([`SessionInfo::news`]).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionNews {
    /// One line: all the owner has not seen yet, the newest first (` · ` between them); once
    /// seen, the last.
    pub text: String,
    /// Unix microseconds: when the newest was told. What a [`NewsSeen`] names it by.
    pub at: u64,
    pub seen: bool,
}

/// Without the text, which is never logged.
impl std::fmt::Debug for SessionNews {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionNews")
            .field("at", &self.at)
            .field("seen", &self.seen)
            .finish_non_exhaustive()
    }
}

/// `POST /fleet/v1/sessions/{id}/news`: the owner saw the session's news, up to the one told at
/// [`SessionNews::at`].
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct NewsSeen {
    pub seen: u64,
}

/// `POST /fleet/v1/notify`: a session's agent has news for its owner (Claude Code's
/// `PushNotification`). No `Debug`: the message is never logged.
#[derive(Clone, Serialize, Deserialize)]
pub struct NotifyRequest {
    /// Any id the session goes by ([`SessionInfo::is`]).
    pub session_id: String,
    pub message: String,
}

/// The answer to a [`NotifyRequest`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotifyAnswer {
    pub delivered: NewsOutcome,
}

/// What became of a session's news.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NewsOutcome {
    /// At least one device got it.
    Sent,
    /// It waits: the owner is at a view, or a limit delays it.
    Held,
    /// The views show it, and no phone gets it: push is off, no device wants it, or it failed.
    Shown,
    /// It goes nowhere: the session is automated, or there is nothing to tell.
    Off,
}

/// Who says a session needs its owner ([`NeedsYou::source`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlagSource {
    /// The session's agent said so.
    Agent,
    /// A background shell of the session waits on the owner.
    Shell,
    #[default]
    #[serde(other)]
    Unknown,
}

/// A background shell that waits on the session's owner ([`SessionInfo::shell_waits`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShellWait {
    /// The shell's id: the first one's, for a command started over soon after it ended.
    pub shell_id: String,
    /// As [`NeedsYou::what`].
    pub what: String,
    /// Unix milliseconds that shell started.
    pub since: u64,
    /// The session has no running turn and no other pending work than this shell, and others that
    /// wait on its owner too.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub only_work: bool,
    /// The shell has ended. It is still told of for a while: started again, it is the same wait.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ended: bool,
}

/// The Claude Code a running session is on ([`SessionInfo::claude`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClaudeInfo {
    /// The version its process runs.
    pub version: String,
    /// The newer version installed on its machine, which a respawn moves it to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update: Option<String>,
    /// A respawn someone asked for waits for the session's work to end.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
    /// Why its respawn failed, or why the machine stopped respawning sessions by itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// A session's model and effort ([`SessionInfo::model_info`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelInfo {
    /// The model of the session's last answer (`claude-opus-5-5`, or a pool route id).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The effort of the session's last answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The `--model` the session (re)starts with (Claude Code keeps a session's own pick there).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_flag: Option<String>,
    /// The `--effort` the session (re)starts with; none means the profile's default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort_flag: Option<String>,
    /// What fixes the effort whatever is picked (`CLAUDE_CODE_EFFORT_LEVEL`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort_fixed_by: Option<String>,
    /// A change waiting for the session's turn to end, or the last one that failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending: Option<PendingModel>,
    /// How large the conversation was at its last answer, in tokens: what another model has to
    /// read anew.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u64>,
    /// What `fleet_tune` set for it, while that holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tuned: Option<Tuned>,
}

/// What the session's requests go out on since a `fleet_tune` ([`Command::Tune`]), over its own
/// model and effort ([`ModelInfo::tuned`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tuned {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// What it ran on before.
    pub from: ModelEffort,
    /// Who set it: a session's name, or its machine.
    pub by: String,
    /// When (unix ms).
    pub at: u64,
    /// Since when it is off, as its requests went unanswered: the session is back on its own
    /// (unix ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed: Option<u64>,
}

/// A model and an effort, as far as known.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelEffort {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// A model or effort change the agent applies when the session's turn ends
/// ([`ModelInfo::pending`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PendingModel {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Unix milliseconds it was asked for.
    pub since: u64,
    /// Why applying it failed; it is not tried again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// [`crate::fleet::proto::CommandResult::model_change`] values: how a [`Command::SetModel`] went.
pub mod model_change {
    /// The session was restarted on the new choice.
    pub const APPLIED: &str = "applied";
    /// The session is stopped; it starts on the new choice with the next message.
    pub const NEXT_START: &str = "next_start";
    /// The session is mid-turn; the agent restarts it on the new choice when the turn ends.
    pub const AFTER_TURN: &str = "after_turn";
    /// The running session's next model request goes out on it, without a restart
    /// ([`Command::Tune`](super::Command::Tune)).
    pub const NEXT_REQUEST: &str = "next_request";
}

/// The effort levels a session can be set to ([`Command::SetModel`], a dispatch's `effort`).
pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// One of [`EFFORTS`], or `default` (the profile's).
pub fn valid_effort(e: &str) -> bool {
    e == "default" || EFFORTS.contains(&e)
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MachineReport {
    pub protocol: u32,
    pub machine: String,
    pub host: String,
    pub user: String,
    pub cc_version: Option<String>,
    /// `[user@]host` a view uses to `ssh` to this machine; none means it is the viewer's own.
    pub ssh: Option<String>,
    /// Command that runs Claude Code on this machine (a wrapper that sets `CLAUDE_CONFIG_DIR`).
    pub claude_cmd: Option<String>,
    pub capabilities: Vec<String>,
    pub repos: Vec<Repo>,
    pub load: Load,
    pub sessions: Vec<SessionInfo>,
    pub resources: Resources,
    pub pooltime_version: Option<String>,
    /// Active sessions at which the machine counts as full (`max_sessions` in `agent.toml`).
    /// Newer agents send their [`MachineReport::capacity`] here too, for older servers.
    pub max_sessions: Option<u32>,
    /// The Claude Code profiles the agent serves, the default first. Empty from older agents.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<ProfileInfo>,
    /// `heavy` (the default) or `light` (too little memory for builds). `None` from older agents: heavy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<MachineRole>,
    /// `local` (the machine the owner works at) or `remote`. `None` from older agents and
    /// machines that never set it: remote.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<MachineLocation>,
    /// Project weight units the machine carries before it counts as full (a heavy project is
    /// 3, a medium one 2, a light one 1). `None` from older agents: `max_sessions` is used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capacity: Option<u32>,
    /// Its pooltime updates. `None` from older agents.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update: Option<MachineUpdate>,
    /// Where each move this machine takes part in has got to (agents with [`capability::MOVE`]).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub moves: Vec<MoveProgress>,
    /// Sessions this machine exports as peers, live or asleep (agents with [`capability::PEERS`]).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<PeerEntry>,
    /// Revision of `peers`, so a server tells an unchanged list from a new one. `None` from
    /// older agents.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peers_rev: Option<String>,
    /// Its SSH host key (OpenSSH public key format) for shells through the fleet server (agents
    /// with [`capability::SSH`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_host_key: Option<String>,
    /// Who may open a shell here (`[shell] allow_from`): empty, every fleet machine and the
    /// admin's view. The agent enforces it; the server refuses early with it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ssh_allow_from: Vec<String>,
    /// SSH connections the agent serves now (`pooltime ssh`), which its restart ends. `None`
    /// from older agents.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_open: Option<u32>,
}

/// [`PeerEntry::status`] of a background session that has no process now: a message wakes it.
/// Claude Code lists it with no state.
pub const PEER_ASLEEP: &str = "asleep";

/// One session a machine exports as a peer: a live one (its socket path never leaves the
/// machine) or a sleeping background one ([`PEER_ASLEEP`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PeerEntry {
    /// The Claude Code profile the session belongs to.
    pub profile: String,
    pub session_id: String,
    pub job_id: String,
    pub name: String,
    pub status: String,
    pub kind: String,
    pub cwd: String,
    /// Unix milliseconds.
    pub started_at: Option<u64>,
}

/// A peer on another machine, as the server sends it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemotePeer {
    /// The machine the session runs on.
    pub machine: String,
    #[serde(flatten)]
    pub entry: PeerEntry,
}

/// One Claude Code profile (settings dir) an agent serves.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileInfo {
    /// The settings dir's basename without leading dots; `default` for `~/.claude`.
    pub id: String,
    pub label: String,
    /// New sessions start here when a dispatch names no profile.
    pub default: bool,
    /// Its `settings.json` points Claude Code at a pooltime endpoint.
    pub pooled: bool,
    /// The configured folder isn't there.
    pub missing: bool,
    pub claude_version: Option<String>,
    /// Slash commands and skills a new session in this profile could start with.
    pub commands: Vec<CommandInfo>,
    /// The profile's `model` setting, when it has one (`opus`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
}

/// Why the server put a new session on a machine: the rule that decided and the numbers it
/// decided on. In a dispatch's answer and on the session's row ([`FleetSession::placement`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Placement {
    pub machine: String,
    /// [`placement_rule`]: what decided.
    pub rule: String,
    /// One line for people: `mini-a: least loaded · busy 6/12 · load 6.0/18 · 22.0 GB free`.
    pub summary: String,
    /// Set when the machine was over capacity or short of memory and the session started
    /// there anyway (every machine was busy, or it was asked for).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// The project's weight (heavy 3, medium 2, light 1); at most 1 for a light session on a
    /// light machine.
    pub weight: f64,
    /// The machine's busy weight with this session: its working sessions, its placements not
    /// yet reported, and this one.
    pub busy: f64,
    pub capacity: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load1: Option<f64>,
    pub cores: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mem_free_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swap_used_mb: Option<f64>,
    pub mem_pressure: bool,
}

/// [`Placement::rule`] values.
pub mod placement_rule {
    /// The machine named in the request.
    pub const REQUESTED: &str = "requested";
    /// The only machine that could take it.
    pub const ONLY_CHOICE: &str = "only_choice";
    /// The lowest score.
    pub const LEAST_LOADED: &str = "least_loaded";
    /// A session that builds, with the light machines skipped for a heavy one.
    pub const KEPT_OFF_LIGHT: &str = "kept_off_light";
    /// A light session or project on a light machine with room.
    pub const LIGHT_PREFERRED: &str = "light_preferred";
    /// Every machine was over capacity: the least bad one.
    pub const ALL_BUSY: &str = "all_busy";
    /// Every machine was short of memory: the least bad one.
    pub const ALL_UNDER_PRESSURE: &str = "all_under_pressure";
    /// The least loaded machine at the location asked for (`@remote` / `@local`).
    pub const LOCATION: &str = "location";
    /// No machine at the fleet's default location (`[fleet] start_on`) could take it: the pick
    /// among the others.
    pub const LOCATION_FALLBACK: &str = "location_fallback";
}

/// Server view of a session: the machine currently holding it plus its info.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FleetSession {
    pub machine: String,
    #[serde(flatten)]
    pub info: SessionInfo,
    /// Why the server placed it there, when it did (sessions it started lately). Left out
    /// otherwise and by older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<Placement>,
    /// When its machine was last heard from (Unix ms): set only on the rows of
    /// [`Snapshot::offline_sessions`], which nothing can be sent to until the machine is back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offline_since: Option<u64>,
}

/// One machine as a view sees it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MachineInfo {
    pub name: String,
    pub host: String,
    pub user: String,
    pub ssh: Option<String>,
    pub claude_cmd: Option<String>,
    pub cc_version: Option<String>,
    pub online: bool,
    pub repos: Vec<Repo>,
    pub load: Load,
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub resources: Resources,
    #[serde(default)]
    pub pooltime_version: Option<String>,
    /// The Claude Code profiles the machine's agent serves ([`MachineReport::profiles`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<ProfileInfo>,
    /// [`MachineReport::role`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<MachineRole>,
    /// [`MachineReport::location`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<MachineLocation>,
    /// [`MachineReport::capacity`], else its `max_sessions` (older agents).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<u32>,
    /// [`MachineReport::update`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<MachineUpdate>,
    /// [`MachineReport::ssh_open`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_open: Option<u32>,
}

/// Everything a view shows: machines (offline ones included) and the sessions of online ones.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub machines: Vec<MachineInfo>,
    pub sessions: Vec<FleetSession>,
    /// What this server itself can do ([`server_capability`]). A view offers a feature that
    /// needs the server too (a dispatch's profile) only when both the server and the machine
    /// list it. Empty from older servers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub server_capabilities: Vec<String>,
    /// The assistant's summary, when it is on ([`AssistantBrief`]). Left out otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant: Option<AssistantBrief>,
    /// Sessions of machines that are offline, as each last reported them, and those a machine
    /// back online has not listed again yet: each with [`FleetSession::offline_since`]. They are
    /// shown, not acted on, and come back in `sessions` once their machine lists them. Not in
    /// `sessions`, so older views (and every command) never take them for live ones. Empty from
    /// older servers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offline_sessions: Vec<FleetSession>,
    /// The owner is at a pooltime view right now (a view reported input lately): the phone app
    /// posts no local notification while it is. False (left out) from older servers.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub owner_active: bool,
    /// SSH connections the server relays now (`pooltime ssh`). Empty from older servers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ssh_sessions: Vec<SshSessionInfo>,
    /// Where a new session that names no machine goes (`[fleet] start_on`). Left out by older
    /// servers, which place it on any machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_on: Option<StartOn>,
    /// The update that failed, while it holds the other machines back. Left out by older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_problem: Option<UpdateProblem>,
}

/// An update that failed on a machine: the others wait for `pooltime fleet update` or another
/// version (`fleet/server/rollout.rs`). Every screen, and the phone alert, words it from here.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateProblem {
    pub machine: String,
    /// The version it did not get to.
    pub version: String,
    /// The version it last said it runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running: Option<String>,
    /// It went away in its update and has not been back.
    pub offline: bool,
    /// The version is a pin: the next release doesn't try by itself.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// The machines that wait because of it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub waiting: Vec<String>,
    /// What went wrong there, when it says more than the rest.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// [`UpdateProblem::title`] and [`UpdateProblem::body`], for apps.
    pub title: String,
    pub body: String,
}

impl UpdateProblem {
    /// The one `r` tells of, by what `machines` say of themselves; `None` while nothing failed.
    pub fn of(
        r: &RolloutStatus,
        machines: &[MachineInfo],
        waiting: Vec<String>,
    ) -> Option<UpdateProblem> {
        let machine = r.stopped.clone()?;
        let m = machines.iter().find(|m| m.name == machine);
        let why = r.why.as_deref().unwrap_or_default();
        // Older servers don't say `away`.
        let gone = why == OFFLINE_SINCE_UPDATE;
        let offline = (r.away || gone) && !m.is_some_and(|m| m.online);
        let reason = match (gone, offline) {
            (true, true) => String::new(),
            (true, false) => WAS_OFFLINE_AFTER_UPDATE.into(),
            _ => update_cause(&r.target, why),
        };
        let mut p = UpdateProblem {
            version: r.target.clone(),
            running: m.and_then(|m| m.pooltime_version.clone()),
            offline,
            pinned: r.pinned,
            waiting,
            reason: Some(reason).filter(|w| !w.is_empty()),
            machine,
            ..UpdateProblem::default()
        };
        (p.title, p.body) = (p.title(), p.body());
        Some(p)
    }

    /// `update to 1.71.0 failed` or `offline since its update to 1.71.0`.
    pub fn what(&self) -> String {
        match self.offline {
            true => format!("offline since its update to {}", self.version),
            false => format!("update to {} failed", self.version),
        }
    }

    /// `still on 1.70.0`: not of one that is away, as nobody knows.
    pub fn still(&self) -> Option<String> {
        let v = self.running.as_ref().filter(|_| !self.offline)?;
        Some(format!("still on {v}"))
    }

    /// `2 other machines wait`.
    pub fn waits(&self) -> Option<String> {
        match self.waiting.len() {
            0 => None,
            1 => Some("1 other machine waits".into()),
            n => Some(format!("{n} other machines wait")),
        }
    }

    /// The command that is next.
    pub fn todo(&self) -> &'static str {
        match self.offline {
            true => "run pooltime agent doctor on it",
            false => "run pooltime fleet update",
        }
    }

    pub fn title(&self) -> String {
        format!("{}: {}", self.machine, self.what())
    }

    pub fn body(&self) -> String {
        let mut out = Vec::new();
        if let Some(s) = self.still() {
            out.push(format!("Still{}.", s.trim_start_matches("still")));
        }
        out.extend(self.waits().map(|w| format!("{w}.")));
        out.push(match (self.offline, self.pinned) {
            (true, _) => format!("Check that it is on, then {}.", self.todo()),
            (_, true) => "Run pooltime fleet update to try again.".into(),
            _ => "Run pooltime fleet update to try again, or the next release tries by \
                      itself."
                .into(),
        });
        out.join(" ")
    }
}

/// [`RolloutStatus::why`] of a machine that did not come back from its update.
pub const OFFLINE_SINCE_UPDATE: &str = "it has been offline since its update";

/// The same once it is back on the old version.
pub const WAS_OFFLINE_AFTER_UPDATE: &str = "it was offline for too long after its update";

/// Why the update to `version` failed, without what is said around it: an agent's `1.71.0 did
/// not work here: it exited; still on 1.70.0` is `it exited`.
pub fn update_cause(version: &str, why: &str) -> String {
    let bare = why
        .strip_prefix(version)
        .and_then(|w| w.strip_prefix(" did not work here: "))
        .map(|w| w.rsplit_once("; still on ").map_or(w, |(w, _)| w));
    let words: Vec<&str> = bare
        .unwrap_or(why)
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect();
    words.join(" ")
}

/// Capability names a server lists in [`Snapshot::server_capabilities`].
pub mod server_capability {
    /// Keeps the automated tag of sessions ([`SessionInfo::automated`],
    /// `POST /fleet/v1/sessions/{id}/automated`).
    pub const AUTOMATED: &str = "automated";
    /// Keeps one order for pinned sessions across machines ([`SessionInfo::pin_order`] is a
    /// place in it): two pins on different machines can swap.
    pub const PIN_ORDER: &str = "pin_order";
    /// Forwards a dispatch's `profile` to the agent (an older server drops it, and the
    /// session would start in the machine's default profile).
    pub const PROFILES: &str = "profiles";
    /// Runs the assistant: `judge`/`compare` commands, [`Snapshot::assistant`] and a
    /// [`ReportAnswer`] body on `POST report`.
    pub const ASSISTANT: &str = "assistant";
    /// Asks a session for what the owner needs before they decide
    /// (`POST /fleet/v1/assistant/items/{id}/ask`).
    pub const ASSISTANT_ASK: &str = "assistant_ask";
    /// Shows and changes the assistant's rules (`/fleet/v1/assistant/rules`, admin).
    pub const ASSISTANT_RULES: &str = "assistant_rules";
    /// Keeps a rule that a session proposes until the owner accepts it, and the addresses of
    /// projects' trackers (`/fleet/v1/assistant/trackers`).
    pub const ASSISTANT_OWNERS: &str = "assistant_owners";
    /// Says on an item what its question links to (`looks`), when it was asked (`asked_at`) and
    /// why no judge has read it (`unread`).
    pub const ASSISTANT_LOOKS: &str = "assistant_looks";
    /// Takes `images` with an answer (`POST /fleet/v1/assistant/items/{id}/answer`).
    pub const ASSISTANT_IMAGES: &str = "assistant_images";
    /// Takes `answers` (one per question of a dialog) for an answer's `text`, says how they went
    /// (`sent_as`), and on an item whether a hook waits for them (`hook`).
    pub const ASSISTANT_ANSWERS: &str = "assistant_answers";
    /// Gives a decision as a question dialog (an item's `brief.dialog`), with what happened `since`
    /// it was asked, how it was asked before (`asked.quote`, `first_at`, `times`, `earlier`) and how
    /// it was `answered` in its session (listed under `answered`); keeps a job the owner put off
    /// (`later`, listed under `jobs`); takes `POST /fleet/v1/assistant/items/{id}/looked`.
    pub const ASSISTANT_DIALOG: &str = "assistant_dialog";
    /// Shows a session's permission prompts to the owner's views and takes Allow or Deny for one
    /// (`/fleet/v1/sessions/{id}/prompt`), on machines with [`super::capability::PROMPT_ANSWERS`].
    pub const PROMPT_ANSWERS: &str = "prompt_answers_2";
    /// Pages a transcript from a given time (`GET …/transcript_page?at=`), on machines with
    /// [`super::capability::TRANSCRIPT_AT`].
    pub const TRANSCRIPT_AT: &str = "transcript_at";
    /// Takes a `send_id` with a reply (`POST /fleet/v1/sessions/{id}/reply`), and `dialog` and
    /// `answers` for an open question. With a machine that lists [`super::capability::REPLY_ONCE`],
    /// sending the same one again is always safe.
    pub const REPLY_ONCE: &str = "reply_once";
    /// Pairs port tunnels (`/fleet/v1/tunnels`).
    pub const TUNNEL: &str = "tunnel";
    /// Takes chunked uploads for a session's machine (`/fleet/v1/sessions/{id}/uploads`).
    pub const UPLOADS: &str = "uploads";
    /// Places by project weight and lists weights and suggestions (`/fleet/v1/weights`).
    pub const WEIGHTS: &str = "weights";
    /// Keeps Claude Code config bundles and secrets for agents (`/fleet/v1/sync/{profile}`,
    /// `/fleet/v1/secrets`).
    pub const CONFIG_SYNC: &str = "config_sync";
    /// Brokers MCP servers' sign-ins (`/fleet/v1/mcp/{profile}/{name}`, `/fleet/v1/mcp-broker`).
    pub const MCP_BROKER: &str = "mcp_broker";
    /// Relays attach streams (`/fleet/v1/attach`): a view opens a session on a machine
    /// reporting `attach` through the server only when the server lists this too.
    pub const ATTACH: &str = "attach";
    /// Moves sessions between machines (`POST /fleet/v1/sessions/{id}/move`, `/fleet/v1/moves`).
    pub const MOVE: &str = "move";
    /// Removes a session that can't be reached (`POST /fleet/v1/sessions/{id}/remove`): off the
    /// list at once, and on its machine when that is back.
    pub const REMOVE_AWAY: &str = "remove_away";
    /// Starts sessions with no project (a dispatch's `folder`): an older server ignores the
    /// field and fails to place the session.
    pub const HOME_FOLDER: &str = "home_folder";
    /// Changes a session's model and effort (`POST /fleet/v1/sessions/{id}/model`) and forwards
    /// a dispatch's `effort`.
    pub const SESSION_MODEL: &str = "session_model";
    /// Respawns a session on its machine's installed Claude Code
    /// (`POST /fleet/v1/sessions/{id}/respawn`).
    pub const RESPAWN: &str = "respawn";
    /// Relays SSH connections to machines (`/fleet/v1/ssh`, `pooltime ssh`).
    pub const SSH: &str = "ssh";
    /// Checks a move before its session is told anything (the `checking` step), and runs only
    /// that check for a move asked for with `"check": true` (an older server would move it).
    pub const MOVE_CHECK: &str = "move_check";
}

/// `POST /fleet/v1/ssh`: a machine or the admin view asks for one SSH connection to `machine`.
/// The answer is a [`TunnelGrant`]: connect `/fleet/v1/ssh/{id}/client` within `expires_in`
/// seconds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshRequest {
    pub machine: String,
}

/// One machine a shell can be opened on, as `GET /fleet/v1/ssh/hosts` lists it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SshHost {
    pub name: String,
    /// Its SSH host key, OpenSSH public key format (`ssh-ed25519 AAAA...`).
    pub host_key: String,
    pub online: bool,
    /// `local` (the machine the owner works at) or `remote`; `None` from older servers and
    /// machines that never set it: remote.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<MachineLocation>,
}

/// The answer to `GET /fleet/v1/ssh/hosts`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SshHosts {
    /// The asker's own machine name, when a machine asks (it is left out of `hosts`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub me: Option<String>,
    /// The asker's own location, when a machine asks and has set one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub me_location: Option<MachineLocation>,
    /// The server says where machines are (`location`, `me_location`); false from older ones,
    /// whose silence says nothing about which machine is the laptop.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub locations: bool,
    pub hosts: Vec<SshHost>,
}

/// An SSH connection the fleet server relays now ([`Snapshot::ssh_sessions`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SshSessionInfo {
    /// The machine the shell runs on.
    pub machine: String,
    /// Who opened it: `machine <name>` or `view <name>`.
    pub from: String,
    /// When it opened (Unix ms).
    pub since_ms: u64,
}

/// One file of a profile's config bundle as the server holds it (`GET /fleet/v1/sync/{profile}`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncFile {
    /// Bundle path (`config/settings.json`, `memory/git:host/o/r/MEMORY.md`, ...).
    pub path: String,
    /// The server's write counter when this copy was stored.
    pub seq: u64,
    /// Hex SHA-256 of the body (of the last body, for a tombstone).
    pub sha256: String,
    /// When the writing machine last edited it (ms since the epoch): newest wins a conflict.
    pub edited_ms: u64,
    /// The machine that wrote it.
    pub machine: String,
    pub exec: bool,
    /// Deleted: a tombstone.
    pub deleted: bool,
    /// Base64 of the content; empty for a tombstone.
    pub body: String,
}

/// `GET /fleet/v1/sync/{profile}?since=N[&limit=M]`: what changed after write `since`, a page
/// at a time.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncIndex {
    /// The next `since`: the server's write counter now, or with `more` the last file's.
    pub seq: u64,
    pub files: Vec<SyncFile>,
    /// More files follow: ask again since `seq`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub more: bool,
}

/// One write in `POST /fleet/v1/sync/{profile}`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncChange {
    pub path: String,
    /// The `seq` of the server copy this change was made from; 0 when there was none.
    pub base_seq: u64,
    pub sha256: String,
    pub edited_ms: u64,
    pub exec: bool,
    pub deleted: bool,
    /// Base64 of the content; empty for a deletion.
    pub body: String,
    /// Win even over a concurrent write (a seed's first contact); the server's copy is kept as a
    /// conflict copy.
    pub force: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncPush {
    pub changes: Vec<SyncChange>,
}

/// What became of one [`SyncChange`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum SyncOutcome {
    /// Stored (or already the server's copy) as write `seq`.
    Accepted { path: String, seq: u64 },
    /// Stored as write `seq` over a concurrent write, kept as conflict copy `conflict`.
    Won {
        path: String,
        seq: u64,
        conflict: String,
    },
    /// A newer concurrent write stays; this change was kept as conflict copy `conflict`. `current`
    /// is the server's copy, to apply.
    Lost {
        path: String,
        conflict: String,
        current: SyncFile,
    },
    /// Merged with a concurrent write (MCP servers, by server name) and stored as `current`,
    /// to apply.
    Merged { path: String, current: SyncFile },
    /// Refused (bad path, too big, another machine's folder).
    Refused { path: String, reason: String },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncPushAnswer {
    pub outcomes: Vec<SyncOutcome>,
}

/// `GET /fleet/v1/secrets`: every secret the server holds, by name. Credentials: never logged.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretsAnswer {
    pub secrets: BTreeMap<String, String>,
}

impl std::fmt::Debug for SecretsAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretsAnswer")
            .field("names", &self.secrets.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// The fleet account's Bitwarden login (`pooltime secrets`): `GET /fleet/v1/secrets/login`
/// hands it to machines, `PUT` takes it from one (`pooltime secrets share`). Credentials: never
/// logged (`Debug` prints none of them).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretsLogin {
    pub client_id: String,
    pub client_secret: String,
    pub password: String,
}

impl std::fmt::Debug for SecretsLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretsLogin { … }")
    }
}

/// `GET /fleet/v1/secrets/login`: the login, or `None` when the server holds none (never set,
/// or removed: agents then take out the copy they saved).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretsLoginAnswer {
    pub login: Option<SecretsLogin>,
    /// When it was last set (ms since the epoch); 0 with none.
    pub updated_ms: u64,
}

/// `PUT /fleet/v1/secrets/login`'s answer: whether the server's login changed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretsLoginShareAnswer {
    pub changed: bool,
}

/// `POST /fleet/v1/secrets/adopt`: a sign-in a machine's agent read from a command-line tool
/// (`gh auth token`, …), to hand to every machine as secrets. Credentials: never logged.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretAdoptRequest {
    /// The tool it came from (`gh`), for `pooltime server secret list`.
    pub tool: String,
    /// Environment variable name to value.
    pub values: BTreeMap<String, String>,
}

impl std::fmt::Debug for SecretAdoptRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretAdoptRequest")
            .field("tool", &self.tool)
            .field("names", &self.values.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// What the server did with an adopted sign-in's names.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretAdoptAnswer {
    /// Stored: new, or a new value.
    pub changed: Vec<String>,
    /// Already held this value from this machine.
    pub unchanged: Vec<String>,
    /// Left as the owner chose (set, or removed, by an admin on the fleet server).
    pub kept: Vec<String>,
}

/// One MCP server the fleet server signs in to (`GET /fleet/v1/mcp-broker`). Never a token.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpBrokered {
    pub profile: String,
    pub name: String,
    /// The upstream MCP server's URL.
    pub url: String,
    /// `ok`, `needs_login` (the sign-in was refused: sign in again) or `error` (the last
    /// refresh failed for a reason that may pass, e.g. the network).
    pub status: String,
    /// When the access token expires (ms since the epoch); 0: unknown.
    pub expires_ms: u64,
    /// When it was signed in or last refreshed.
    pub updated_ms: u64,
    /// Why the last refresh failed (an OAuth error code or a transport error; never a body).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The repo this sign-in is bound to (config sync's repo key, `git__host__owner__repo`):
    /// machines write it into that repo's local scope only. `None`: every repo's (user scope).
    /// Listed only to a client that asks with `?repos=1`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// The machine whose own Claude Code sign-in this is (`pooltime agent mcp adopt`), while
    /// the broker still holds that sign-in. `None`: signed in on the fleet server.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adopted_from: Option<String>,
}

/// `POST /fleet/v1/mcp-broker/{profile}/{name}/adopt`: hand a sign-in Claude Code made on a
/// machine to the broker (a transfer: the machine stops using its copy once this succeeds).
/// Every token and the client secret are credentials: never logged (see `Debug`).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpAdoptRequest {
    /// The MCP server's URL, as the machine's Claude Code connects to it.
    pub url: String,
    /// Bind it to this repo (config sync's key), for a server a repo's local scope or
    /// `.mcp.json` defines.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// The client Claude Code registered (or was given) with the authorization server.
    pub client_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    pub refresh_token: String,
    /// The scope Claude Code was granted (asked for again on refresh).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// The authorization server Claude Code signed in with: the broker's own discovery must
    /// find the same one, or the client id means nothing there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
}

impl std::fmt::Debug for McpAdoptRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpAdoptRequest")
            .field("url", &self.url)
            .field("repo", &self.repo)
            .field("issuer", &self.issuer)
            .finish_non_exhaustive()
    }
}

/// The answer to an adopt: `adopted` (the broker took the sign-in and refreshed it once),
/// `adopted-before` (it took this very sign-in earlier, a hand-over whose answer was lost: the
/// machine's copy is used up), or `already` (the broker already holds another working sign-in
/// for the name at that URL; the machine's own is unused, not used up). Either way the machine
/// stops using its own.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpAdoptAnswer {
    pub outcome: String,
}

/// On every adopt answer of a fleet server that answers an adopt which used nothing with 424
/// (an older one used 502): a machine takes any 5xx from such a server as no answer, and a 502
/// with an error body from one without it as a refusal.
pub const ADOPT_ANSWER_HEADER: &str = "x-pooltime-adopt";

/// `POST /fleet/v1/mcp-broker/{profile}/{name}/adopt-check`: whether the broker took the
/// sign-in whose refresh token hashes to `token_hash` (SHA-256 hex) from a machine, without
/// handing anything over. Answered with an [`McpAdoptAnswer`]: `adopted-before` or `not-taken`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpAdoptCheck {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    pub token_hash: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpBrokerList {
    pub servers: Vec<McpBrokered>,
    /// The server proxies the pool's own MCP (`pool_health`, `pool_usage`, …) to machines at
    /// [`POOL_MCP_PATH`]: it runs inside the pool. `false` from an older server too.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pool_mcp: bool,
    /// Why it doesn't, when it doesn't (for `pooltime agent doctor`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool_mcp_off: Option<String>,
    /// The server takes sign-ins with a localhost callback ([`McpLoginRequest::callback_port`])
    /// and their relay ([`McpFinishRequest`]); `false` from an older server, which would
    /// ignore the port and register a client with its own callback instead.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub local_callbacks: bool,
}

/// Where the fleet server proxies the pool's MCP for machines (machine tokens only).
pub const POOL_MCP_PATH: &str = "/fleet/v1/pool-mcp";

/// Where the fleet server's own MCP (`fleet_start`, `fleet_machines`) is, followed by the
/// Claude Code profile id (machine tokens only).
pub const FLEET_MCP_PREFIX: &str = "/fleet/v1/fleet-mcp/";

/// `POST /fleet/v1/mcp-broker/{profile}/{name}/login`: start a sign-in. The client secret (for
/// a server without dynamic registration) is a credential: never logged.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpLoginRequest {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Bind the sign-in to this repo (its config sync key): machines use it in that repo only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Sign in like a Claude Code plugin: the browser comes back to
    /// `http://localhost:PORT/callback` on the machine it runs on (the redirect a server's
    /// pre-registered public client allows, e.g. Slack's), not to the fleet server; that machine
    /// relays the code ([`McpFinishRequest`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callback_port: Option<u16>,
}

impl std::fmt::Debug for McpLoginRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpLoginRequest")
            .field("url", &self.url)
            .field("client_id", &self.client_id)
            .field("client_secret", &self.client_secret.as_ref().map(|_| "…"))
            .field("scope", &self.scope)
            .field("repo", &self.repo)
            .field("callback_port", &self.callback_port)
            .finish()
    }
}

/// The link to open (on any device) to finish a sign-in, and until when it works.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpLoginAnswer {
    pub authorize_url: String,
    pub expires_ms: u64,
    /// Where the browser comes back to (absent from a server older than localhost callbacks,
    /// which ignores `callback_port`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
}

/// `POST /fleet/v1/mcp-broker/finish`: what the browser came back with to a localhost callback,
/// relayed by the machine that caught it. The code and state are credentials: never logged.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpFinishRequest {
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// The authorization server's `error` (the owner said no).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl std::fmt::Debug for McpFinishRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpFinishRequest")
            .field("code", &self.code.as_ref().map(|_| "…"))
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

/// How a relayed sign-in ended: `signed-in`, `unknown-state` (never issued, already used or
/// expired) or `failed` (with `error`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpFinishAnswer {
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// What stopped a session, as the assistant's peek classifies it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StallKind {
    Question,
    Permission,
    Offer,
    LooseEnds,
    SilentEnd,
    Waiting,
    BuriedAsk,
}

/// What the judge decided to do with a stall.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Send `reply` to the session.
    Reply,
    /// Ask the owner (`owner_question`).
    Hold,
    /// Nothing to do.
    Leave,
}

/// The kind of decision that is always the owner's, at every level and care.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskType {
    None,
    Money,
    Public,
    Contact,
    Direction,
    Secrets,
    Destructive,
    Physical,
    RiskyDeploy,
}

impl AskType {
    /// Whether the owner must be asked: every type but `None`.
    pub fn always_ask(self) -> bool {
        self != AskType::None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    High,
    Medium,
    Low,
}

/// [`Command::Judge`]'s answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JudgeVerdict {
    pub stall: StallKind,
    pub verdict: Verdict,
    pub ask_type: AskType,
    #[serde(default)]
    pub reply: Option<String>,
    #[serde(default)]
    pub owner_question: Option<String>,
    #[serde(default)]
    pub steps: Vec<String>,
    #[serde(default)]
    pub suggested_answers: Vec<String>,
    pub reason: String,
    #[serde(default)]
    pub precedent: Option<String>,
    /// A standing rule answers this word for word.
    #[serde(default)]
    pub rule_cited: bool,
    pub confidence: Confidence,
    pub decision_key: String,
    #[serde(default)]
    pub reversible: bool,
    /// Stays on the machine and in the session's own branch: no shared-branch merge, release,
    /// deploy, publish or message.
    #[serde(default)]
    pub private: bool,
    /// What the reply rests on (newer agents). Without it, or when the quote is not found, the
    /// server takes no confidence for `high`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::fleet::grounds::or_none"
    )]
    pub grounds: Option<crate::fleet::grounds::Grounds>,
    /// What the session has not given the owner yet (newer agents): the third move is to ask it
    /// for that.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "crate::fleet::ask::known"
    )]
    pub missing: Vec<crate::fleet::ask::Missing>,
    /// Whether the question it was told is still listed waits for the owner (newer agents, and
    /// only when it was told of one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub earlier_stands: Option<bool>,
    /// The owner's brief, written in the same run (newer agents; absent from older ones).
    #[serde(flatten)]
    pub brief: ItemBrief,
}

/// One past stall and how the owner settled it, for the judge ([`Command::Judge`]`.examples`).
/// The text fields are the session's and the owner's words: the judge reads them fenced, as
/// data.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JudgeExample {
    #[serde(default)]
    pub project: String,
    /// The kind of stall, as [`StallKind`] names it (text, so a kind an agent doesn't know
    /// can't fail the whole command).
    #[serde(default)]
    pub stall: String,
    #[serde(default)]
    pub days_ago: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub would_have_said: Option<String>,
    /// `answered`, `agreed`, `dismissed`, `wrong` or `undone`.
    #[serde(default)]
    pub owner: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_text: Option<String>,
    /// What the owner said was wrong, for one marked wrong.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// The owner's brief of a stall, as the judge writes it: what is going on, what the owner has to
/// decide, and what it would do in their place. Every field may be missing (an older agent, or a
/// judge that left it out); a view then shows its rule of thumb. Free text the server tidies
/// ([`ItemBrief::tidy`]) before storing, and a view never trusts its lengths either.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemBrief {
    /// What is going on as one text: written by older agents, and else made from the facts
    /// ([`ItemBrief::sum_up`]) for the servers and views that know only it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// What is going on, one fact each, the one that matters most first.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "facts_or_none"
    )]
    pub facts: Vec<BriefFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs: Option<String>,
    /// `reply`, `dismiss`, `open`, `wait` or `none`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommend_action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommend_reply: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommend_why: Option<String>,
    /// `rule`, `habit`, `precedent`, `session` or `guess`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommend_basis: Option<String>,
    /// What is being decided, as a short noun phrase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// The separate things a session asks at once (two or more), else empty.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "parts_or_none"
    )]
    pub parts: Vec<BriefPart>,
    /// What the owner has to see before answering ("the new layout in PR #88").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub look_first: Option<String>,
    /// The question wants the owner to do something themselves, or asks whether they did. None from
    /// an agent that doesn't say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<bool>,
    /// The job in one clause ("Set the values of the data form").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_what: Option<String>,
    /// The place to do it, where the session or what it names says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_where: Option<Place>,
    /// What exactly, step by step: only what stands in the texts the judge was given.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "steps_or_none"
    )]
    pub todo: Vec<TodoStep>,
    /// The decision as Claude Code's question dialog, a question each: the session's own with the
    /// assistant's picks, or the one the assistant made of what it wrote. It says all that `needs`,
    /// `parts` and `recommend_reply` do, which stay for views that don't know it. Empty: a view
    /// makes it from what the session asked.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "dialog_or_none"
    )]
    pub dialog: Vec<DialogQuestion>,
    /// What the session did since it asked, on one line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// What the owner wrote to it since, where that answers nothing ("the footer").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yours_about: Option<String>,
    /// Where those stand, as written: of each text with a step the lines around them too, so that the
    /// owner reads what the steps are said to be. Set by the agent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub passages: Vec<TodoPassage>,
    /// Every other place that may have steps, whether it does or not. Set by the agent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<TodoAlso>,
    /// What those were read from, for the next look at the same question. Set by the agent, and only
    /// for an agent: views don't get it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub todo_read: Option<TodoRead>,
    /// The judge said that the answer can't be undone. Set by the server when it is tidied.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub irreversible: bool,
}

/// The facts that read as facts: a slip in one, or a later shape, costs neither the others nor the
/// verdict or the item they come with.
fn facts_or_none<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<BriefFact>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    let all = v.as_array().cloned().unwrap_or_default();
    Ok(all
        .into_iter()
        .filter_map(|f| serde_json::from_value(f).ok())
        .collect())
}

/// The steps that read as steps ([`facts_or_none`]).
fn steps_or_none<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<TodoStep>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    let all = v.as_array().cloned().unwrap_or_default();
    Ok(all
        .into_iter()
        .filter_map(|f| serde_json::from_value(f).ok())
        .collect())
}

/// The questions that read as questions ([`facts_or_none`]).
fn dialog_or_none<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<DialogQuestion>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    let all = v.as_array().cloned().unwrap_or_default();
    Ok(all
        .into_iter()
        .filter_map(|q| serde_json::from_value(q).ok())
        .collect())
}

/// One question of a decision, as Claude Code's question dialog has it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DialogQuestion {
    /// Its tab: a word or two.
    pub header: String,
    pub question: String,
    /// Whose words the question and its options are.
    pub whose: Whose,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub multi_select: bool,
    /// In order. "Type something else" is never among them.
    pub options: Vec<DialogOption>,
    /// The options (from 0) the assistant would pick: one, or more with `multi_select`. Empty: it
    /// has none, and `why` says why.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pick: Vec<usize>,
    /// What the pick rests on; none without a pick, and for one that asks the session
    /// ([`OptionMeans::Ask`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub basis: Option<PickBasis>,
    /// Why this pick, or why none, as one sentence.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// An answer does something that lasts (a merge, a release, a delete): the pick is shown, and
    /// never chosen for the owner before they do.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub lasting: bool,
    /// From an agent to its server only, which goes by them and drops them: what the pick rests on
    /// in the judge's own word ([`ItemBrief::BASES`]), and whether the question asks for a sign-off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rests: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sign_off: Option<bool>,
}

/// One option of a [`DialogQuestion`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DialogOption {
    /// The answer: what goes to the session, word for word.
    pub label: String,
    /// What happens then. Never sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// What it says of a job, where it does.
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "means_or_none"
    )]
    pub means: Option<OptionMeans>,
}

/// What an option comes to beyond its words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OptionMeans {
    /// The owner did it. Never picked for them.
    Done,
    /// Not yet: the job stays on the owner's page.
    Later,
    /// Not an answer: the assistant asks the session for what is missing (the item's `ask` route)
    /// and the decision stays. The one option that is the assistant's in a dialog of the session's.
    Ask,
}

fn means_or_none<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<OptionMeans>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(v).ok())
}

/// Whose words a question and its options are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Whose {
    /// All the session's: the dialog it has open, word for word.
    Its,
    /// The question and its options stand in the session's message; the header is the assistant's.
    ItsList,
    /// The question does; the options are the assistant's.
    MyOptions,
    /// All the assistant's, for a question that can't be read alone. Anything this version doesn't
    /// know too: it is then never shown as the session's.
    #[default]
    MyWording,
    /// All the assistant's: the session asked nothing.
    NothingAsked,
}

impl<'de> Deserialize<'de> for Whose {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Whose, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        Ok(match v.as_str().unwrap_or_default() {
            "its" => Whose::Its,
            "its_list" => Whose::ItsList,
            "my_options" => Whose::MyOptions,
            "nothing_asked" => Whose::NothingAsked,
            _ => Whose::MyWording,
        })
    }
}

/// What a pick rests on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PickBasis {
    /// A standing rule of the owner's.
    Rule,
    /// What the owner answered or said before.
    Answer,
    /// Nothing of the owner's; anything this version doesn't know too.
    Guess,
}

impl<'de> Deserialize<'de> for PickBasis {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<PickBasis, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        Ok(match v.as_str().unwrap_or_default() {
            "rule" => PickBasis::Rule,
            "answer" => PickBasis::Answer,
            _ => PickBasis::Guess,
        })
    }
}

/// A place the owner opens.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Place {
    pub label: String,
    /// An address or a path on the session's machine; empty where only words say it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub target: String,
}

/// What happened in the session since it asked, counted by code.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SinceAsked {
    /// Its messages since, and the owner's to it.
    pub messages: u32,
    pub yours: u32,
    /// `messages` is at least that: older ones are no longer read.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub at_least: bool,
    /// The first sentence of its newest one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub newest: Option<String>,
    /// When it stopped after it went on (Unix ms); none while it works, or when it never went on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped_at: Option<u64>,
}

/// Something that was said at a time (Unix ms).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SaidAt {
    pub at: u64,
    pub text: String,
}

/// One thing the owner is to do.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoStep {
    /// The action, with its value and where, as the text it comes from says it. A judge gives the
    /// words it quotes. With a `value` or a `note` it ends in `: ` and that. One that is `open`
    /// begins with [`TodoStep::OPEN`], as a view that doesn't know `open` shows it as it stands.
    #[serde(rename = "do", alias = "quote")]
    pub text: String,
    /// The exact value to set, as the source has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Not settled yet: it can't be done now, and `note` says what it waits for.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub open: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Where that stands: `message` (the one that asks), `an earlier message`, `a later message`,
    /// `issue #163`, `docs/ops/shop.md`.
    #[serde(default)]
    pub from: String,
    /// Where that opens. Set by the agent, never by the judge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

impl TodoStep {
    pub const OPEN: &'static str = "Not settled yet: ";

    /// What it is about, without its value or note, and without the mark of an open one.
    pub fn what(&self) -> &str {
        let text = self.text.strip_prefix(Self::OPEN).filter(|_| self.open);
        let text = text.unwrap_or(&self.text);
        let rest = self.value.as_deref().or(self.note.as_deref());
        let name = rest.and_then(|r| text.strip_suffix(r)?.strip_suffix(": "));
        name.unwrap_or(text)
    }
}

/// The part of a text that has steps, or something the judge took for one: from its heading and the
/// line that leads it in to the sentence after it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TodoPassage {
    /// As [`TodoStep::from`] and [`TodoStep::link`]. One without a line left says how many it had.
    pub from: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// When it was written (Unix ms), where it is another message than the one that asks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    /// How many lines the passage has: those of 1 to `of` that `lines` hasn't are left out.
    pub of: u32,
    /// How many more the text has outside of the passage.
    #[serde(skip_serializing_if = "is_zero")]
    pub rest: u32,
    pub lines: Vec<TodoLine>,
}

/// A line of a [`TodoPassage`]: an item, a row, a line of code, or a sentence of a paragraph.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TodoLine {
    /// Its place in the passage, from 1.
    pub n: u32,
    /// As written, with its markdown and its mark (`- `, `2. `).
    pub text: String,
    /// How far in it begins.
    #[serde(skip_serializing_if = "is_zero")]
    pub deep: u32,
    /// Which step of [`ItemBrief::todo`] it is; none for what only stands around those.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<u32>,
    /// It says what the steps under it are: the line that leads them in, the head of their table, the
    /// item they are in.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub over: bool,
    /// It is right after the last step of the passage, whatever it says: shown wherever that step is.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub after: bool,
    /// A step too, one more than [`ItemBrief::todo`] has room for.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub extra: bool,
    /// It goes on in the paragraph of the line before.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub joined: bool,
    /// A line of code: no markdown.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub code: bool,
}

/// A place that may have steps.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TodoAlso {
    /// `#163`, `docs/ops/shop.md`, `an earlier message`.
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// When a message was written (Unix ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    /// What of it the judge didn't have ([`TodoAlso::UNREAD`] and those after it).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub why: Vec<String>,
    /// Nothing the question says points there: another message of the session, or what only those name.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub other: bool,
    /// How many places it stands for, where it only counts them.
    #[serde(skip_serializing_if = "is_zero")]
    pub more: u32,
}

/// What steps were read from, and which lines were marked: hashes and places, no text. While the
/// message that asks and its sources are the same, the next look keeps those marks.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TodoRead {
    /// Of what asks.
    pub asks: String,
    /// Of each source that what asks names, or that has a mark, by its title.
    pub sources: BTreeMap<String, String>,
    pub marks: Vec<TodoMark>,
}

/// Lines that were marked as one step.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TodoMark {
    /// Of the text they are in.
    pub text: String,
    pub line: u32,
    pub lines: u32,
    /// Of what they say: another version may tell the lines apart otherwise.
    pub says: String,
    /// The judge said that what it wants is not settled.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub open: bool,
}

impl TodoAlso {
    /// It couldn't be read.
    pub const UNREAD: &'static str = "unread";
    /// It was not looked at.
    pub const SKIPPED: &'static str = "skipped";
    /// Only its start was read.
    pub const CUT: &'static str = "cut";
    /// Only one section of it was read.
    pub const SECTION: &'static str = "section";
    /// It has more comments than the last ones.
    pub const COMMENTS: &'static str = "comments";
    /// Some of it is by someone who may not write to its repository.
    pub const STRANGER: &'static str = "stranger";
}

/// One thing that is going on.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefFact {
    #[serde(default)]
    pub state: FactState,
    pub text: String,
}

/// How a fact stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FactState {
    /// Finished: it needs nothing more.
    Done,
    /// Not finished, or still running; any state this version doesn't know too.
    #[default]
    Open,
    /// It waits on someone or something outside the session.
    Blocked,
}

impl<'de> Deserialize<'de> for FactState {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<FactState, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        let s = v.as_str().unwrap_or_default().trim().to_lowercase();
        Ok(match s.as_str() {
            "done" => FactState::Done,
            "blocked" => FactState::Blocked,
            _ => FactState::Open,
        })
    }
}

/// The parts, or none where they aren't as expected: a judge's slip in them, or a later shape,
/// never costs the verdict or the item they come with.
fn parts_or_none<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<BriefPart>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(v).unwrap_or_default())
}

/// One question of a session that asks several.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BriefPart {
    /// A word or two for it in the reply ("Colour").
    pub label: String,
    pub ask: String,
    pub options: Vec<String>,
    /// Which option (from 0) the judge would pick.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pick: Option<usize>,
    /// What the pick rests on, as [`ItemBrief::recommend_basis`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub basis: Option<String>,
    /// Whether it asks for a sign-off or an approval of something shown, as the judge read it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sign_off: Option<bool>,
    /// How many of its answers were too long to list. Set when it is tidied.
    #[serde(skip_serializing_if = "none_left_out")]
    pub left_out: usize,
}

impl BriefPart {
    /// What each answer to `parts` is said under, so that whoever reads them all as one text knows
    /// which is whose: its label, or the question's own words where that is empty, only
    /// punctuation or another's too, or else its number.
    pub fn labels(parts: &[BriefPart]) -> Vec<String> {
        // One line, with no colon or stop: one follows it.
        let tidy = |s: &str| {
            let s = s.replace([':', '\n', '\r', '\t'], " ");
            let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
            let s = s.trim_matches(|c: char| !c.is_alphanumeric() && !matches!(c, '(' | ')' | '"'));
            if s.chars().any(char::is_alphanumeric) {
                s.to_owned()
            } else {
                String::new()
            }
        };
        let only_once = |all: &[String], n: usize| {
            let same = |s: &&String| s.to_lowercase() == all[n].to_lowercase();
            !all[n].is_empty() && all.iter().filter(same).count() == 1
        };
        let own: Vec<String> = parts.iter().map(|p| tidy(&p.label)).collect();
        let asked: Vec<String> = (0..parts.len())
            .map(|n| match only_once(&own, n) {
                true => own[n].clone(),
                false => tidy(&parts[n].ask),
            })
            .collect();
        (0..parts.len())
            .map(|n| match only_once(&asked, n) {
                true => asked[n].clone(),
                false => format!("Question {}", n + 1),
            })
            .collect()
    }
}

fn none_left_out(n: &usize) -> bool {
    *n == 0
}

impl BriefPart {
    /// Whether its pick rests on nothing of the owner's.
    pub fn guessed(&self) -> bool {
        self.pick.is_some() && !ItemBrief::grounded(self.basis.as_deref())
    }

    /// Whether a guess may answer it where something has to be looked at first (`look`): only
    /// when the judge said it is no sign-off, and neither the question nor `reply` reads as one.
    pub(crate) fn guessable(&self, look: bool, reply: &str) -> bool {
        use crate::fleet::guess::approves;
        match self.sign_off {
            Some(true) => false,
            Some(false) => !look || ![&self.ask, &self.label, reply].into_iter().any(approves),
            None => !look,
        }
    }
}

/// What the server knows of an item when it tidies its brief ([`ItemBrief::tidy`]).
#[derive(Clone, Copy, Debug)]
pub struct BriefOf<'a> {
    /// Held for the owner: only then is anything a guess, or in parts.
    pub held: bool,
    pub suggested: &'a [String],
    /// Everything that says what is asked: the session's own question and the judge's.
    pub asked: &'a [&'a str],
    pub ask_type: AskType,
    pub stall: StallKind,
    /// The verdict's own reply, when it was to reply and the item is held all the same.
    pub reply: Option<&'a str>,
    /// Why the judge decided as it did.
    pub reason: &'a str,
    /// Whether the judge said the reply can be undone.
    pub reversible: bool,
    /// Whether the judge pointed at what it found (a memory entry, a turn of the transcript).
    pub cited: bool,
}

impl ItemBrief {
    /// The actions a judge writes. A stored brief may also say [`ItemBrief::GUESS`].
    pub const ACTIONS: [&'static str; 5] = ["reply", "dismiss", "open", "wait", "none"];
    /// The action of a reply that is only a guess. Its own word, so that a server or view from
    /// before guesses, which would show any `reply` as "I'd say", doesn't know it and shows
    /// nothing.
    pub const GUESS: &'static str = "guess";
    pub const BASES: [&'static str; 5] = ["rule", "habit", "precedent", "session", "guess"];
    /// The longest option of a part that is kept. An option is what a number sends, so a longer
    /// one is left out, never cut.
    pub const OPTION_MAX: usize = 120;
    /// The longest recommended reply that is kept: the same, never cut.
    pub const REPLY_MAX: usize = 2000;
    /// The longest topic, and fact, that is kept whole; a topic is cut on screen, where its row is full.
    pub const TOPIC_MAX: usize = 60;
    pub const FACT_MAX: usize = 72;
    /// The most facts that are kept.
    pub const FACTS: usize = 4;
    /// The longest of what the owner is asked, in one line.
    pub const NEEDS_MAX: usize = 160;
    /// The longest step of what the owner is to do, and the most of them.
    pub const STEP_MAX: usize = 600;
    pub const STEPS: usize = 24;
    /// The most lines of all passages together, their most bytes, and the most other places.
    pub const LINES: usize = 60;
    pub const LINES_MAX: usize = 8 * 1024;
    pub const ALSO: usize = 24;

    /// Whether it says nothing at all.
    pub fn is_empty(&self) -> bool {
        *self == ItemBrief::default()
    }

    /// Whether the question points to where the steps it has not may stand: then to ask for them is no
    /// suggestion.
    pub fn steps_elsewhere(&self) -> bool {
        self.also.iter().any(|a| !a.other) || !self.passages.is_empty()
    }

    /// Whether the judge wrote none of it (it may still have the session's own questions as
    /// parts).
    pub fn unread(&self) -> bool {
        self.summary.is_none()
            && self.facts.is_empty()
            && self.needs.is_none()
            && self.recommend_action.is_none()
            && self.job != Some(true)
            && self.todo.is_empty()
    }

    /// Put every fact the summary doesn't say in it, whole: an older server screens a guess by the
    /// summary and an older view shows it, and neither knows facts.
    pub fn sum_up(&mut self) {
        let mut all = self.summary.take().unwrap_or_default().trim().to_owned();
        for f in &self.facts {
            let text = f.text.trim().trim_end_matches('.');
            if text.is_empty() || all.contains(text) {
                continue;
            }
            if !all.is_empty() {
                all.push_str(if all.ends_with(['.', '!', '?', '…']) {
                    " "
                } else {
                    ". "
                });
            }
            all.push_str(text);
            if !text.ends_with(['!', '?', '…']) {
                all.push('.');
            }
        }
        self.summary = (!all.is_empty()).then_some(all);
    }

    /// Whether a recommendation on `basis` rests on something of the owner's. One that doesn't
    /// say is taken for a guess.
    pub fn grounded(basis: Option<&str>) -> bool {
        matches!(
            basis.map(|b| b.trim().to_lowercase()).as_deref(),
            Some("rule" | "habit" | "precedent")
        )
    }

    /// Whether it suggests an answer, to all of it or to one of its questions, that rests on
    /// something of the owner's.
    pub fn suggests_grounded(&self) -> bool {
        let reply = self.recommend_reply.is_some()
            && Self::grounded(self.recommend_basis.as_deref())
            && !self.is_guess();
        let theirs = |q: &DialogQuestion| {
            !q.pick.is_empty() && matches!(q.basis, Some(PickBasis::Rule | PickBasis::Answer))
        };
        reply
            || self.parts.iter().any(|p| p.pick.is_some() && !p.guessed())
            || self.dialog.iter().any(theirs)
    }

    /// Say what is going on as `new` does, and keep what this one asks and suggests.
    pub fn told_by(&mut self, new: ItemBrief) {
        if !new.facts.is_empty() {
            self.facts = new.facts;
            self.summary = new.summary;
        }
        self.topic = self.topic.take().or(new.topic);
        self.since = new.since.or(self.since.take());
        if self.dialog.is_empty() {
            self.dialog = new.dialog;
        }
    }

    /// Whether it says to leave the item as it is: nothing is needed of the owner.
    pub fn leaves(&self) -> bool {
        self.recommend_action.as_deref() == Some("wait")
    }

    /// Whether the reply it recommends for a held item is only a guess.
    pub fn is_guess(&self) -> bool {
        match self.recommend_action.as_deref().map(str::trim) {
            Some(a) if a.eq_ignore_ascii_case(Self::GUESS) => true,
            Some(a) if a.eq_ignore_ascii_case("reply") => {
                !Self::grounded(self.recommend_basis.as_deref())
            }
            // A server from before guesses drops the action it doesn't know, not the reply.
            None => {
                self.recommend_reply.is_some()
                    && self.recommend_basis.is_some()
                    && !Self::grounded(self.recommend_basis.as_deref())
            }
            _ => false,
        }
    }

    /// Give a held item's guess its own action ([`ItemBrief::GUESS`]).
    pub fn mark_guess(&mut self) {
        if self.is_guess() {
            self.recommend_action = Some(Self::GUESS.into());
            if self.recommend_basis.as_deref() != Some("session") {
                self.recommend_basis = Some("guess".into());
            }
        }
    }

    /// The brief as the server stores it: each field one paragraph of one line, cut to its
    /// limit, no home folder in it, an action or basis it doesn't know dropped, and on a held
    /// item a recommended reply that isn't one of its suggested answers dropped.
    ///
    /// A guess (see [`crate::fleet::guess`]) is kept only on a held item, only when it is one of
    /// its answers, and never where the kind of decision, what is asked or the reply is one the
    /// owner alone settles, or something has to be looked at first: it becomes "none", with
    /// why. A part's pick the same. `None` when nothing is left.
    pub fn tidy(self, of: &BriefOf) -> Option<ItemBrief> {
        use crate::fleet::guess;
        fn known(s: Option<String>, of: &[&str]) -> Option<String> {
            let s = s?.trim().to_lowercase();
            of.contains(&s.as_str()).then_some(s)
        }
        let key = |s: &str| {
            s.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase()
        };

        // What is asked, whole: before anything is cut.
        let needs = self.needs.clone().unwrap_or_default();
        let topic = self.topic.clone().unwrap_or_default();
        let summary = self.summary.clone().unwrap_or_default();
        let facts = self.facts.clone();
        let rec_why = self.recommend_why.clone().unwrap_or_default();
        // Every fact, those that are cut or left out below too, and the answers beside a bare yes:
        // what "no" would keep from happening is what "yes" does.
        let around: Vec<&str> = [
            summary.as_str(),
            needs.as_str(),
            of.reason,
            rec_why.as_str(),
        ]
        .into_iter()
        .chain(facts.iter().map(|f| f.text.as_str()))
        .chain(of.suggested.iter().map(String::as_str))
        .collect();
        let direction = of.ask_type == AskType::Direction;
        let unread = self.unread();
        let look = line(self.look_first, 40);
        // Only a judge that says so of every question is taken at its word that there are no steps.
        let physical = of.ask_type == AskType::Physical;
        let job =
            (self.job).map(|j| of.held && of.stall != StallKind::Permission && (j || physical));
        // Two of the same text are two steps: each has its own place.
        let mut todo = Vec::new();
        let mut kept: Vec<Option<u32>> = Vec::new();
        for s in self.todo.into_iter().filter(|_| job == Some(true)) {
            let text = line(Some(s.text), Self::STEP_MAX).filter(|_| todo.len() < Self::STEPS);
            kept.push(text.as_ref().map(|_| todo.len() as u32));
            if let Some(text) = text {
                let from = cut(one_line(&s.from), 60);
                todo.push(TodoStep {
                    text,
                    from,
                    link: s.link,
                    // Copied word for word: whole, or not apart at all.
                    value: s.value.filter(|v| v.chars().count() <= Self::STEP_MAX),
                    open: s.open,
                    note: line(s.note, 90),
                });
            }
        }
        let mut room = Self::LINES;
        let passages = self.passages.into_iter().filter(|_| job == Some(true));
        let passages = passages.map(|mut p| {
            p.from = cut(one_line(&p.from), 60);
            p.lines.truncate(room);
            room -= p.lines.len();
            for l in &mut p.lines {
                l.text.retain(|c| !c.is_control());
                l.step = l.step.and_then(|n| *kept.get(n as usize)?);
            }
            p
        });
        let passages = passages.filter(|p| p.of > 0).collect();
        let also = self.also.into_iter().filter(|_| job == Some(true));
        let also = also.take(Self::ALSO).map(|a| TodoAlso {
            label: cut(one_line(&a.label), 60),
            ..a
        });
        let also = also.collect();
        let todo_read = self.todo_read.filter(|_| job == Some(true));
        let kind = guess::barred_kind(of.ask_type, of.stall)
            .or_else(|| (!of.reversible).then_some("this can't be undone."))
            .map(str::to_owned);

        // On the owner's own ground: a rule, or their words on this very thing.
        let ruled = |basis: Option<&str>| match basis {
            Some("rule") => true,
            Some("precedent") => of.cited,
            _ => false,
        };
        let mut dropped = false;

        let mut parts: Vec<BriefPart> = Vec::new();
        let asked_parts = if of.held { self.parts } else { Vec::new() };
        let whole: Vec<String> = asked_parts.iter().map(|p| p.ask.clone()).collect();
        for p in asked_parts {
            let raw = p.ask.clone();
            let basis = known(p.basis, &Self::BASES);
            let mut pick = p.pick;
            let mut options: Vec<String> = Vec::new();
            let mut left_out = p.left_out;
            for (n, o) in p.options.iter().enumerate() {
                let text = one_line(o);
                let new = !text.is_empty() && !options.iter().any(|have| key(have) == key(&text));
                // A label with a masked part is no answer in words.
                let whole = !text.contains(crate::fleet::claude::peek::HIDDEN);
                let fits = whole && text.chars().count() <= Self::OPTION_MAX && options.len() < 4;
                let keep = new && fits;
                left_out += usize::from(new && !fits);
                if n == p.pick.unwrap_or(usize::MAX) {
                    pick = keep.then_some(options.len());
                }
                if keep {
                    options.push(text);
                }
            }
            let pick = pick.filter(|n| *n < options.len());
            let mut part = BriefPart {
                label: cut(one_line(&p.label), 40),
                ask: cut(one_line(&asking(&p.ask).ask), Self::NEEDS_MAX),
                options,
                pick,
                basis: None,
                sign_off: p.sign_off,
                left_out,
            };
            if pick.is_some() && !ruled(basis.as_deref()) {
                let reply = pick.map_or("", |n| part.options[n].as_str());
                let whole = BriefPart {
                    ask: raw,
                    ..part.clone()
                };
                let mut around = around.clone();
                around.extend(p.options.iter().map(String::as_str));
                let asked = [whole.ask.as_str(), p.label.as_str()];
                let asked = guess::Asked {
                    asked: &asked,
                    reply,
                    around: &around,
                    direction,
                    for_good: !of.reversible,
                };
                let no = if Self::grounded(basis.as_deref()) {
                    guess::needs_a_rule(&asked, p.sign_off == Some(true))
                } else {
                    kind.is_some()
                        || guess::barred(&asked).is_some()
                        || !whole.guessable(look.is_some(), reply)
                };
                if no {
                    part.pick = None;
                    dropped = true;
                }
            }
            if part.pick.is_some() {
                part.basis = Some(basis.unwrap_or_else(|| "guess".into()));
            }
            if part.ask.is_empty() || part.options.len() < 2 {
                // One of them can't be answered by a number: then none is shown apart.
                parts.clear();
                break;
            }
            parts.push(part);
        }
        if !(2..=4).contains(&parts.len()) {
            parts.clear();
        }

        let whole_reply = |r: Option<String>| {
            line(r, usize::MAX).filter(|r| r.chars().count() <= Self::REPLY_MAX)
        };
        let mut reply = whole_reply(self.recommend_reply);
        if of.held {
            let own = whole_reply(of.reply.map(str::to_owned));
            reply = reply.filter(|r| {
                let mut any = of
                    .suggested
                    .iter()
                    .map(String::as_str)
                    .chain(own.as_deref());
                any.any(|a| key(a) == key(r))
            });
        }
        let mut kept: Vec<BriefFact> = Vec::new();
        for f in self.facts {
            let text = one_line(&f.text);
            let text = cut(text.trim_end_matches(['.', ' ']).to_owned(), Self::FACT_MAX);
            let new = !text.is_empty() && !kept.iter().any(|have| key(&have.text) == key(&text));
            if new {
                kept.push(BriefFact {
                    state: f.state,
                    text,
                });
            }
        }
        // Too many: the last ones go, what blocks it only when nothing else is left.
        while kept.len() > Self::FACTS {
            let last = kept.iter().rposition(|f| f.state != FactState::Blocked);
            kept.remove(last.unwrap_or(kept.len() - 1));
        }
        let mut told = ItemBrief {
            summary: self.summary,
            facts: kept,
            ..ItemBrief::default()
        };
        if told.summary.as_deref().is_none_or(|s| s.trim().is_empty()) {
            told.sum_up();
        }
        let mut b = ItemBrief {
            summary: sentences(told.summary, 180),
            facts: told.facts,
            needs: line(self.needs.map(|n| asking(&n).ask), Self::NEEDS_MAX),
            recommend_action: known(
                self.recommend_action,
                &["reply", "dismiss", "open", "wait", "none", Self::GUESS],
            ),
            recommend_reply: reply,
            recommend_why: line(self.recommend_why, 120),
            recommend_basis: known(self.recommend_basis, &Self::BASES),
            topic: line(self.topic, Self::TOPIC_MAX),
            parts,
            look_first: look,
            job: job.filter(|j| *j),
            passages,
            also,
            todo_read,
            todo,
            job_what: line(self.job_what, 60).filter(|_| job == Some(true)),
            job_where: self.job_where.filter(|_| job == Some(true)).map(|p| Place {
                label: cut(one_line(&p.label), 90),
                target: p.target,
            }),
            // Decided on by the server, which knows the session's own words.
            dialog: Vec::new(),
            since: line(self.since, 100),
            yours_about: line(self.yours_about, 60),
            irreversible: false,
        };
        if !of.held && b.recommend_action.as_deref() == Some(Self::GUESS) {
            // What it would send by itself is what it says.
            b.recommend_action = Some("reply".into());
        }
        if of.stall == StallKind::Permission {
            // Only the session itself can answer one, whatever the judge took it for.
            b.parts.clear();
            b.recommend_reply = None;
            if !unread {
                b.recommend_action = Some("open".into());
            }
            return (!b.is_empty()).then_some(b);
        }
        let says = |b: &ItemBrief| {
            let reply = matches!(b.recommend_action.as_deref(), Some("reply" | Self::GUESS));
            reply && b.recommend_reply.is_some()
        };
        let picked = b.parts.iter().any(|p| p.pick.is_some());
        if picked {
            // Each question has its own: the why is about them, and says which.
            let why = b.recommend_why.take();
            b.recommend_why = why
                .map(|w| if dropped { why_kept(&b.parts, &w) } else { w })
                .map(|w| cut(why_named(&b.parts, &w), 120))
                .filter(|w| !w.is_empty());
            b.recommend_action = Some("none".into());
            b.recommend_reply = None;
            b.recommend_basis = None;
        }
        let text = b.recommend_reply.clone().unwrap_or_default();
        if of.held && (b.is_guess() || (says(&b) && !ruled(b.recommend_basis.as_deref()))) {
            let mut asked: Vec<&str> = of.asked.to_vec();
            asked.extend(whole.iter().map(String::as_str));
            asked.extend([needs.as_str(), topic.as_str()]);
            let asked = guess::Asked {
                asked: &asked,
                reply: &text,
                around: &around,
                direction,
                for_good: !of.reversible,
            };
            // Said only of an act that is named where it is asked, or in an answer.
            let asks: Vec<String> = (of.asked.iter().copied())
                .chain(whole.iter().map(String::as_str))
                .chain([needs.as_str()])
                .map(super::decision::tells_what)
                .collect();
            let bare = (of.asked.iter()).any(|t| guess::bare_ask(&asking(t).ask))
                || guess::bare_ask(&asking(&needs).ask);
            let asks: Vec<&str> = asks.iter().map(String::as_str).collect();
            let answers: Vec<&str> = of.suggested.iter().map(String::as_str).collect();
            let named = || {
                guess::barred(&guess::Asked {
                    asked: &asks,
                    around: if bare { &around } else { &answers },
                    ..asked
                })
            };
            let judges = b.recommend_why.clone().unwrap_or_default();
            let why = if !b.is_guess() {
                // Their answer to a like question is no ground for what can't be undone.
                guess::needs_a_rule(&asked, false).then(|| {
                    let for_good = (!of.reversible).then(|| "this can't be undone.".to_owned());
                    named().or(for_good).unwrap_or(judges)
                })
            } else if text.is_empty() {
                // Not one of the answers: nothing to agree with, and the why is about it.
                Some("none of the answers is backed by a rule or a past answer.".to_owned())
            } else {
                kind.or_else(|| b.look_first.as_ref().map(|l| format!("look at {l} first.")))
                    .or_else(|| guess::barred(&asked).map(|_| named().unwrap_or(judges)))
            };
            match why {
                Some(why) => {
                    b.recommend_action = Some("none".into());
                    b.recommend_reply = None;
                    b.recommend_basis = None;
                    b.recommend_why = Some(why).filter(|w| !w.is_empty());
                }
                None => b.mark_guess(),
            }
        }
        if !picked && !b.parts.is_empty() {
            if says(&b) {
                // One reply to all of it stands over questions nobody picked an answer for.
                b.parts.clear();
            } else {
                b.recommend_action = Some("none".into());
                b.recommend_reply = None;
                b.recommend_basis = None;
            }
        }
        if b.is_empty() {
            return None;
        }
        b.irreversible = !of.reversible;
        Some(b)
    }
}

/// What `why` says of the questions of `parts` that kept their pick: only the sentences that open
/// with the label of one. The rest may argue for a pick that was dropped.
pub(crate) fn why_kept(parts: &[BriefPart], why: &str) -> String {
    let told = |s: &&str| {
        let s = s.trim_start().to_lowercase();
        let mut picked = parts.iter().filter(|p| p.pick.is_some());
        picked
            .any(|p| !p.label.is_empty() && s.starts_with(&format!("{}:", p.label.to_lowercase())))
    };
    let all = why.split_inclusive(['.', '!', '?']).filter(told);
    all.map(str::trim).collect::<Vec<_>>().join(" ")
}

/// The why of a decision with several questions, opening with the label of the one it is about: put
/// there when the judge opened with its answer or another name for it, or when only one question
/// has a pick. What it says of a question whose pick was dropped goes.
fn why_named(parts: &[BriefPart], why: &str) -> String {
    let opens = |s: &str, with: &str| {
        let with = format!("{}:", with.to_lowercase());
        with.len() > 1 && s.to_lowercase().starts_with(&with)
    };
    let first = |s: &str| {
        let w = s
            .split(|c: char| !c.is_alphanumeric())
            .find(|w| !w.is_empty());
        w.unwrap_or_default().to_lowercase()
    };
    // A sentence each, where one after the other opens with a label.
    let mut said: Vec<String> = Vec::new();
    for s in why.split_inclusive(['.', '!', '?']) {
        let label = parts.iter().any(|p| opens(s.trim_start(), &p.label));
        match said.last_mut().filter(|_| !label) {
            Some(last) => last.push_str(s),
            None => said.push(s.trim_start().to_owned()),
        }
    }
    said.retain(|s| {
        let about = parts.iter().find(|p| opens(s, &p.label));
        about.is_none_or(|p| p.pick.is_some())
    });
    let why = said
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if why.is_empty() || parts.iter().any(|p| opens(&why, &p.label)) {
        return why;
    }
    let picked = || {
        let all = parts.iter().filter(|p| p.pick.is_some());
        all.filter(|p| !p.label.is_empty())
    };
    if let Some((head, rest)) = why.split_once(':') {
        let about = picked().find(|p| {
            let answer = p.pick.and_then(|n| p.options.get(n));
            answer.is_some_and(|a| a.eq_ignore_ascii_case(head)) || first(&p.label) == first(head)
        });
        if let Some(p) = about.filter(|_| head.chars().count() <= 40) {
            return format!("{}: {}", p.label, rest.trim_start());
        }
    }
    match (
        picked().next(),
        parts.iter().filter(|p| p.pick.is_some()).count(),
    ) {
        (Some(p), 1) => format!("{}: {why}", p.label),
        _ => why,
    }
}

/// `s` as one paragraph of one line, with no control character and no home folder in it.
pub(crate) fn one_line(s: &str) -> String {
    let para = s.trim().split("\n\n").next().unwrap_or("");
    let one: String = para
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    crate::fleet::guess::no_home_paths(&crate::fleet::guess::plain(&one))
}

/// Cut at a word, where there is one to cut at.
pub(crate) fn cut(one: String, max: usize) -> String {
    if one.chars().count() <= max {
        return one;
    }
    let head: String = one.chars().take(max.saturating_sub(1)).collect();
    let whole = one.chars().nth(max.saturating_sub(1)) == Some(' ');
    let head = match head.rfind(' ') {
        Some(at) if !whole => &head[..at],
        _ => head.as_str(),
    };
    format!("{}…", head.trim_end_matches([' ', ',', ';', ':', '.', '…']))
}

/// [`one_line`], [`cut`]; `None` when nothing is left.
pub(crate) fn line(s: Option<String>, max: usize) -> Option<String> {
    let one = one_line(&s?);
    (!one.is_empty()).then(|| cut(one, max))
}

/// The same, cut at the end of its last sentence that fits, when there is one.
fn sentences(s: Option<String>, max: usize) -> Option<String> {
    let one = one_line(&s?);
    if one.chars().count() > max {
        let head: String = one.chars().take(max + 1).collect();
        let end = head
            .char_indices()
            .zip(head.chars().skip(1))
            .filter(|((_, c), next)| matches!(c, '.' | '!' | '?') && *next == ' ')
            .map(|((at, c), _)| at + c.len_utf8())
            .last();
        if let Some(end) = end {
            return Some(head[..end].to_owned());
        }
    }
    (!one.is_empty()).then(|| cut(one, max))
}

/// What goes on in one project, for the two lines on where it stands ([`Command::Summarise`]):
/// what the server already knows of its open items and sessions, from one profile only. All of
/// it is the sessions' own text, which the model reads fenced, as data.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SummaryInput {
    /// What waits on the owner or is to check, the longest wait first.
    pub items: Vec<SummaryItem>,
    /// Open items beyond those listed.
    #[serde(skip_serializing_if = "none_left_out")]
    pub more_items: usize,
    /// Its sessions, those at work first.
    pub sessions: Vec<SummarySession>,
    #[serde(skip_serializing_if = "none_left_out")]
    pub more_sessions: usize,
    /// What the assistant answered there lately, a line each.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub handled: Vec<String>,
    /// The last two lines, so that what still holds keeps its wording.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<ProjectSummary>,
}

/// An open item of a [`SummaryInput`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SummaryItem {
    pub session: String,
    /// The kind of stall, as [`StallKind`] names it.
    pub stall: String,
    pub waiting_minutes: u64,
    /// Only to check when there is a minute: nothing waits on it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub to_check: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs: Option<String>,
    /// The session's question, where there is no brief to say what it needs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
}

/// A session of a [`SummaryInput`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SummarySession {
    pub name: String,
    /// `working`, `waiting`, `idle`, `scheduled` or `done`.
    pub state: String,
    /// Claude Code's own line on what it does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting_for: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub prs: Vec<SummaryPr>,
}

/// A pull request of a [`SummarySession`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SummaryPr {
    pub number: u64,
    pub title: String,
    /// `open`, `draft`, `merged` or `closed`.
    pub state: String,
    /// `running`, `passed` or `failed`, for one that is open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checks: Option<String>,
}

/// Where a project stands, in two lines a view shows: nothing in it is an answer, and nothing
/// reads it but a view and the next summary.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSummary {
    /// Where it is and what it is stuck on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overall: Option<String>,
    /// What goes on without the owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moving: Option<String>,
}

impl ProjectSummary {
    /// The longest of its lines.
    pub const LINE_MAX: usize = 110;

    /// Both as one plain line, cut at the end of a sentence or else at a word. `None` without
    /// the first: there is then nothing to show.
    pub fn tidy(self) -> Option<ProjectSummary> {
        let tidy = |s: Option<String>| {
            let plain = s?.replace("**", "").replace('`', "");
            sentences(Some(no_links(&shown_only(&plain))), Self::LINE_MAX)
        };
        let overall = tidy(self.overall)?;
        Some(ProjectSummary {
            overall: Some(overall),
            moving: tidy(self.moving),
        })
    }
}

/// Endings of files and technologies that no address has.
const NO_HOST: [&str; 29] = [
    "js", "mjs", "cjs", "ts", "tsx", "jsx", "json", "jsonl", "toml", "yaml", "yml", "html", "css",
    "txt", "lock", "go", "rb", "php", "java", "kt", "kts", "sql", "swift", "csv", "xml", "png",
    "svg", "pdf", "log",
];
/// Endings of files that are countries too: a file only beside another one.
const FILE_OR_HOST: [&str; 5] = ["md", "rs", "py", "sh", "cc"];

/// Where in `word` an address without a scheme starts: a host with a name for its last part, and
/// something after it (`evil.example/pay`, not `Node.js/Deno`, `README.md/CHANGELOG.md` or
/// `v1.2/v1.3`).
fn bare_address(word: &str) -> Option<usize> {
    let end = word.find(['/', '?', '#'])?;
    if word[end + 1..].is_empty() && !word[end..].starts_with('/') {
        return None;
    }
    let host = &word[..end];
    // Without a port.
    let host = match host.rsplit_once(':') {
        Some((h, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => h,
        _ => host,
    };
    let part = |c: char| c.is_alphanumeric() || c == '.' || c == '-';
    let at = host
        .char_indices()
        .rev()
        .take_while(|(_, c)| part(*c))
        .last()?
        .0;
    let (name, last) = host[at..].rsplit_once('.')?;
    let ending = |list: &[&str], e: &str| list.iter().any(|l| l.eq_ignore_ascii_case(e));
    let after = word[end + 1..].trim_end_matches(|c: char| !c.is_alphanumeric());
    let beside = after.rsplit_once('.').map_or("", |(_, e)| e);
    let file = |e: &str| ending(&NO_HOST, e) || ending(&FILE_OR_HOST, e);
    if ending(&NO_HOST, last) || (ending(&FILE_OR_HOST, last) && file(beside)) {
        return None;
    }
    (!name.is_empty() && last.chars().count() >= 2 && last.chars().all(char::is_alphabetic))
        .then_some(at)
}

/// `text` with the words of its Markdown links and without any address.
fn no_links(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("](") {
        let (before, after) = rest.split_at(at);
        let mut deep = 0;
        let end = after[1..].char_indices().find_map(|(n, c)| {
            deep += i32::from(c == '(') - i32::from(c == ')');
            (deep == 0).then_some(n + 2)
        });
        match (before.rfind('['), end) {
            (Some(open), Some(end)) => {
                out.push_str(&before[..open]);
                out.push_str(&before[open + 1..]);
                rest = &after[end..];
            }
            _ => {
                out.push_str(before);
                out.push_str("](");
                rest = &after[2..];
            }
        }
    }
    out.push_str(rest);
    let mut left: Vec<String> = Vec::new();
    for word in out.split_whitespace() {
        let low = word.to_ascii_lowercase();
        let at = ["http://", "https://", "www."].iter();
        let at = at.filter_map(|a| low.find(a)).min();
        let Some(at) = at.or_else(|| bare_address(word)) else {
            left.push(word.to_owned());
            continue;
        };
        // What ends the sentence stays, at the word before it.
        let end = word.chars().last().filter(|c| ".,;:!?".contains(*c));
        let head = word[..at].trim_end_matches(['<', '(', '"', '\'']);
        if !head.is_empty() {
            left.push(head.to_owned());
        }
        if let (Some(end), Some(last)) = (end, left.last_mut()) {
            if !last.ends_with(['.', ',', ';', ':', '!', '?']) {
                last.push(end);
            }
        }
    }
    left.join(" ")
}

/// `text` without the characters that show nothing but change how what is around them shows
/// (text that turns direction, joins or hides).
fn shown_only(text: &str) -> String {
    text.chars().filter(|c| !hides(*c)).collect()
}

/// Whether `c` shows nothing itself, as [`shown_only`] takes out.
pub(crate) fn hides(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{061C}' | '\u{180E}' | '\u{200B}'..='\u{200F}'
        | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}'
        | '\u{E0000}'..='\u{E01EF}')
}

/// A session's text as it goes into a [`SummaryInput`]: one line of at most `max` characters,
/// with no home folder in it. `None` when nothing is left.
pub(crate) fn summary_text(text: &str, max: usize) -> Option<String> {
    line(Some(shown_only(text)), max)
}

/// [`Command::Compare`]'s answer: whether what the assistant would have said matches what the
/// owner said.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompareVerdict {
    pub matched: bool,
    pub reason: String,
    /// What kind of decision the owner's own answer made: one of the always-ask types, or
    /// `none`. Absent from an older agent: not known, and then never counted toward a raise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_ask_type: Option<AskType>,
}

/// The assistant's summary in a [`Snapshot`], for views and the status line.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AssistantBrief {
    /// Bumps when the assistant's state changes, so a view knows to refetch.
    pub version: u64,
    /// Stalls waiting on the owner.
    pub needs_you: u32,
    /// Session ids being judged now.
    #[serde(default)]
    pub judging: Vec<String>,
    /// The global Pause is on.
    #[serde(default)]
    pub paused: bool,
    /// Level per session id; only sessions at `shadow` or above.
    #[serde(default)]
    pub levels: BTreeMap<String, Level>,
}

/// One session's level and care.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSetting {
    pub level: Level,
    pub care: Care,
}

/// What the server tells a machine's agent in the body of `POST report`'s answer. Empty (`{}`)
/// when the assistant is off; an older agent ignores the body.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReportAnswer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant: Option<MachineAssistant>,
    /// The pooltime version the fleet wants its machines on. Left out by older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<FleetUpdate>,
    /// The server relays inference to the pool it runs in ([`INFERENCE_PATH`]), so machines
    /// point their Claude Code at their agent's loopback relay. Left out (false) by older
    /// servers and by a server that runs in no pool.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inference_relay: bool,
    /// With `inference_relay`: the URLs machines may know the relayed pool by (its network
    /// names with its port, `inference_url`). A profile using one of them moves to the relay.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inference_relay_urls: Vec<String>,
    /// The machine's sessions tagged automated, whose shells it needn't check. Left out by
    /// older servers, which ignore such a session's flag all the same.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub automated: Vec<String>,
    /// The machine's name: another than it reported once it was renamed, for its `agent.toml`.
    /// Left out by older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// The cleanup times the server sets for this machine, empty when none. Left out by older
    /// servers and by one that can't read its config: the machine then keeps what it last heard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<CleanupTimes>,
}

/// Cleanup times the fleet server sets for one machine (`[fleet.machines."NAME".cleanup]` in its
/// `config.toml`). Each stands for the key of the same name in the machine's own `[cleanup]`;
/// what isn't set here is as it is there. Only how long, never whether cleanup runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CleanupTimes {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unclaimed_hours: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree_idle_hours: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_output_hours: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_days: Option<u64>,
}

impl CleanupTimes {
    pub const KEYS: [&'static str; 4] = [
        "unclaimed_hours",
        "worktree_idle_hours",
        "build_output_hours",
        "old_days",
    ];
    /// The longest time that can be set: a year, in hours.
    pub const MAX: u64 = 365 * 24;

    pub fn is_empty(&self) -> bool {
        *self == CleanupTimes::default()
    }

    fn slot(&mut self, key: &str) -> Option<&mut Option<u64>> {
        match key {
            "unclaimed_hours" => Some(&mut self.unclaimed_hours),
            "worktree_idle_hours" => Some(&mut self.worktree_idle_hours),
            "build_output_hours" => Some(&mut self.build_output_hours),
            "old_days" => Some(&mut self.old_days),
            _ => None,
        }
    }

    /// The least `key` can be: 0 turns the build output rule off, and would delete at once for
    /// the others.
    fn least(key: &str) -> u64 {
        u64::from(key != "build_output_hours")
    }

    /// Set `key`, or with `None` leave it to the machine again.
    pub fn set(&mut self, key: &str, value: Option<u64>) -> Result<(), String> {
        let slot = self
            .slot(key)
            .ok_or_else(|| format!("{key} can't be set here, only {}", Self::KEYS.join(", ")))?;
        let least = Self::least(key);
        if value.is_some_and(|v| !(least..=Self::MAX).contains(&v)) {
            return Err(format!("{key} must be from {least} to {}", Self::MAX));
        }
        *slot = value;
        Ok(())
    }

    /// The times that are set, by key.
    pub fn list(mut self) -> Vec<(&'static str, u64)> {
        let value = |k: &&'static str| Some((*k, (*self.slot(k)?)?));
        Self::KEYS.iter().filter_map(value).collect()
    }

    /// As they count: one that is too small isn't set, and [`CleanupTimes::MAX`] is the most.
    pub fn valid(mut self) -> CleanupTimes {
        for key in Self::KEYS {
            if let Some(slot) = self.slot(key) {
                *slot = slot
                    .filter(|v| *v >= Self::least(key))
                    .map(|v| v.min(Self::MAX));
            }
        }
        self
    }
}

impl std::fmt::Display for CleanupTimes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let set: Vec<String> = self
            .list()
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        f.write_str(&set.join(", "))
    }
}

/// Which pooltime version a fleet's machines follow (`pooltime server update-policy`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetPolicy {
    /// The fleet server's own version (the default).
    #[default]
    Server,
    /// The newest release, as each machine finds it.
    Latest,
    /// One version, named by the owner; machines newer than it go back to it.
    Pinned,
    #[serde(other)]
    Unknown,
}

/// What the fleet server tells each agent about versions: in every report's answer
/// ([`ReportAnswer::update`]) and in `whoami`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FleetUpdate {
    pub policy: TargetPolicy,
    /// The version to run: the server's own, or the pinned one. `None` with `latest`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The fleet server's own pooltime version.
    pub server_version: String,
    /// The newest Claude Code any online machine reports, to compare this machine's with.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claude_code_newest: Option<String>,
    /// When an admin last ran `pooltime fleet update` (unix ms), sent for 30 minutes after it:
    /// update now, without waiting for session turns, and retry soon. Older agents ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nudge_ms: Option<u64>,
    /// This machine waits for its turn to go to another version, and why; `version` is then the
    /// one it runs. Left out by older servers, which send every machine at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waits: Option<String>,
}

/// Where the fleet's update is, one machine at a time (`fleet/server/rollout.rs`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RolloutStatus {
    /// The version machines go to.
    pub target: String,
    /// The machine that may update now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<String>,
    /// The machine whose failure stopped it, and why.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// It failed by going away in its update.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub away: bool,
    /// The target is a pin: a new release changes nothing.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// Machines passed over, and why: they can't go there, or are tried again later.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub passed: BTreeMap<String, String>,
}

/// The fleet server's own update, for `pooltime fleet update` (`GET`/`POST /fleet/v1/update`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerUpdate {
    /// This server process's version.
    pub running: String,
    /// The binary installed on its host now, when it can tell.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installed: Option<String>,
    /// Where the host goes: the pin, else the newest release. `None`: GitHub couldn't be asked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// What machines' agents are told to run (`FleetUpdate.version`; `None` under `latest`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents_target: Option<String>,
    pub policy: TargetPolicy,
    /// The host's last self-update (`self-update.json`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt: Option<SelfUpdateAttempt>,
    /// The nudge agents are being sent, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nudge_ms: Option<u64>,
    /// A `POST`'s outcome: `current`, `updating`, `restarting`, `blocked` or `unknown`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// Why, for `blocked` and `unknown`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// This server's restart keeps open SSH connections and port tunnels (it runs in a
    /// supervised pool). False from older servers, whose restart cuts them.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub keeps_ssh: bool,
    /// Whose turn it is. `None` from older servers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollout: Option<RolloutStatus>,
}

/// One self-update of the server's host, as `self-update.json` keeps it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SelfUpdateAttempt {
    pub at_ms: u64,
    pub from: String,
    pub to: String,
    /// `updated`, or why not.
    pub result: String,
    pub ok: bool,
}

/// `POST /fleet/v1/update`'s body.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateRequest {
    /// Say what would happen; start nothing, nudge nobody.
    pub check: bool,
}

/// Where a machine's pooltime updates stand ([`MachineReport::update`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateState {
    /// On the fleet's version (or ahead of it).
    #[default]
    Current,
    /// Behind, and the update is waiting for its next try.
    Behind,
    /// Behind, but a session turn or a command is running; it updates once they finish.
    Deferred,
    /// Installed and restarted onto the new version.
    Updated,
    /// The last try failed (it tries again later).
    Failed,
    /// It can't update itself here: built from source, installed where this user can't write
    /// (needs root), or a version Homebrew can't install.
    Blocked,
    /// `auto_update` is off.
    Off,
    #[serde(other)]
    Unknown,
}

impl UpdateState {
    pub fn label(self) -> &'static str {
        match self {
            UpdateState::Current => "current",
            UpdateState::Behind => "behind",
            UpdateState::Deferred => "deferred",
            UpdateState::Updated => "updated",
            UpdateState::Failed => "failed",
            UpdateState::Blocked => "blocked",
            UpdateState::Off => "off",
            UpdateState::Unknown => "unknown",
        }
    }
}

/// A machine's pooltime updates, as its agent reports them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MachineUpdate {
    /// `auto_update` in its `agent.toml`.
    pub auto_update: bool,
    pub state: UpdateState,
    /// The version it is heading to, when behind.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// One line for people: what happened last, or why it waits.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Unix milliseconds of the last install attempt.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt_ms: Option<u64>,
    /// What the last install attempt came to (`updated 1.19.0 → 1.20.0`, `failed: …`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
}

/// The assistant's settings for one machine.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MachineAssistant {
    /// Stalls waiting on the owner, per profile.
    #[serde(default)]
    pub needs_you: BTreeMap<String, u32>,
    #[serde(default)]
    pub paused: bool,
    /// This machine's sessions, by session id.
    #[serde(default)]
    pub sessions: BTreeMap<String, SessionSetting>,
}

/// A GitHub project as `owner/repo`: an owner of letters, digits and `-`, a name of those and
/// `.`/`_`, neither starting with `-` or `.`. Safe to put in a clone URL and a folder name.
pub fn valid_github_project(p: &str) -> bool {
    let Some((owner, name)) = p.split_once('/') else {
        return false;
    };
    let ok = |w: &str, extra: &str| {
        !w.is_empty()
            && w.len() <= 100
            && !w.starts_with(['-', '.'])
            && w.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || extra.contains(c))
    };
    ok(owner, "") && ok(name, "._") && name != ".." && !name.ends_with(".git")
}

#[cfg(test)]
#[test]
fn github_projects_are_owner_slash_repo_and_safe() {
    for ok in ["acme/app", "a-b/c.d_e", "o/x.git2"] {
        assert!(valid_github_project(ok), "{ok}");
    }
    for bad in [
        "app", "a/b/c", "-a/b", "a/-b", "a/.b", "a/..", "a/b.git", "a b/c", "a/b c", "/b", "a/",
        "a_b/c",
    ] {
        assert!(!valid_github_project(bad), "{bad}");
    }
}

/// Where a move of a session between machines is. The server drives the steps; each side's
/// agent reports the one it is in ([`MoveProgress`]), and the server's own view of the whole
/// move is [`Moving`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveStep {
    Requested,
    /// The machines check the move before the session is told anything
    /// ([`capability::MOVE_CHECK`]).
    Checking,
    WindingDown,
    Stopping,
    Packing,
    Uploading,
    Uploaded,
    Downloading,
    Cloning,
    Unpacking,
    Prepared,
    Committed,
    Resuming,
    Running,
    CleaningUp,
    Done,
    Aborting,
    Aborted,
    Failed,
    /// A step a newer agent or server has that this build doesn't know.
    #[serde(other)]
    Unknown,
}

/// Which end of a move an agent is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveSide {
    Source,
    Target,
    /// A side a newer agent or server has that this build doesn't know.
    #[serde(other)]
    Unknown,
}

/// The pack (tar of a session's transcript and carried files) a source agent uploaded.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PackRef {
    pub upload_id: String,
    pub size: u64,
    pub sha256: String,
}

/// A file the pack left out, and why (too big, over the total, unreadable).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Skipped {
    pub path: String,
    pub bytes: u64,
    pub why: String,
}

/// What one check of a move is about ([`CheckFinding`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckKind {
    /// The source's checkout (a rebase in progress and the like).
    Checkout,
    /// The session's repo on the target: there, or to be cloned.
    Repo,
    /// Where the session would go on the target.
    Destination,
    /// Free disk on the target.
    Disk,
    /// git on the target.
    Git,
    /// Claude Code on the target.
    Claude,
    /// The session's profile on the target.
    Profile,
    /// The move's size against the pack's and rsync's limits.
    Size,
    /// The session itself (its row, folder or transcript) on the source.
    Session,
    /// A machine could not run the check.
    Agent,
    /// How the session's commits would go ([`capability::MOVE_GIT_SSH`]): its finding names
    /// the [`GitWay`].
    GitPath,
    /// A kind a newer agent has that this build doesn't know.
    #[serde(other)]
    Unknown,
}

/// One thing a move's check found: a `blocking` one ends the move before the session is told
/// anything; the others are said with it. `text` is for people and names no absolute path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckFinding {
    pub kind: CheckKind,
    pub text: String,
    #[serde(default)]
    pub blocking: bool,
    /// A [`CheckKind::GitPath`] finding's way: the one the move takes. Older agents and servers
    /// leave it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub way: Option<GitWay>,
}

impl CheckFinding {
    /// A finding that ends the move.
    pub fn block(kind: CheckKind, text: impl Into<String>) -> CheckFinding {
        CheckFinding {
            kind,
            text: text.into(),
            blocking: true,
            way: None,
        }
    }

    /// A finding said with the move.
    pub fn note(kind: CheckKind, text: impl Into<String>) -> CheckFinding {
        CheckFinding {
            kind,
            text: text.into(),
            blocking: false,
            way: None,
        }
    }

    /// The [`CheckKind::GitPath`] finding saying the move's commits go `way`.
    pub fn git_way(way: GitWay, text: impl Into<String>) -> CheckFinding {
        CheckFinding {
            kind: CheckKind::GitPath,
            text: text.into(),
            blocking: false,
            way: Some(way),
        }
    }
}

/// Which ways over fleet SSH a move's commits may take, as the server's trust rules allow
/// them ([`capability::MOVE_GIT_SSH`] on both ends). The git remote is always the last way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GitRoutes {
    /// The source takes shells from the target: the target may fetch from the source's repo.
    pub fetch: bool,
    /// The target takes shells from the source: the source may push into the target's repo.
    pub push: bool,
}

/// The way a move's commits go ([`capability::MOVE_GIT_SSH`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitWay {
    /// The target fetches them from the source's repo over fleet SSH.
    Fetch,
    /// The source pushes them into the target's repo over fleet SSH.
    Push,
    /// Through the git remote: the session's commit is there already, or the pack's bundle
    /// carries the commits; only when neither (the bundle did not fit, or doesn't apply) the
    /// source pushes them to a temporary branch `pooltime/move/<move id>` (commits only, never
    /// the uncommitted work) that the target deletes once it has fetched it.
    Remote,
    /// No git way worked in the check: the commits go in the pack's bundle.
    Pack,
    /// Not known (no check said, or a way a newer server has that this build doesn't know):
    /// the target tries fetching over ssh, then the commits' bundle the pack carries, then the
    /// git remote.
    #[serde(other)]
    Unknown,
}

/// What the source did when the target asked it to put the commits on the git remote
/// ([`Command::MoveGitPush`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitRemote {
    /// Pushed to the move's temporary branch `pooltime/move/<move id>`.
    Pushed,
    /// The session's commit is on the git remote already (seen with `git ls-remote`).
    OnRemote,
    /// Neither: the commits come only in the pack's bundle, if at all.
    Failed,
    #[serde(other)]
    Unknown,
}

/// The source's answer to [`Command::MoveGitPush`], passed on to the target in
/// [`Command::MoveGitPushed`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitPushed {
    pub how: GitRemote,
    /// Why it failed, for the log (no paths).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// What a move's source asks of the git transport ([`Command::MoveStart`]'s `git`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitPlan {
    /// The way to take first, as the check found it ([`GitWay::Unknown`] when no check said);
    /// the move falls back to the pack's bundle, then the git remote, by itself.
    pub way: GitWay,
    /// The target's name for the session's repo (where [`GitWay::Push`] pushes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
}

/// What the source found of the git ways for a move's check ([`MoveSurvey::git`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GitSurvey {
    /// ssh from the source to the target works; `None`: not tried (no route).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub push_ssh: Option<bool>,
    /// The session's commit is on the git remote already, under one of its branches (seen with
    /// `git ls-remote`).
    pub on_remote: bool,
    /// `git push --dry-run` of the move's temporary branch passes; `None`: not tried (the
    /// commit is on the remote already, or there is no remote).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_push: Option<bool>,
    /// Why ssh or the dry run failed, for the check's finding (no paths).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub why: Vec<String>,
}

/// How much a move would write, as the source estimates it before the session is told
/// anything.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MoveEstimate {
    /// The checkout's files written on the target, before compression: the whole work tree
    /// after its excludes, its git-ignored files and its changes ([`capability::MOVE_TREE`]).
    pub files_bytes: u64,
    /// The conversation's files (written in the profile's folder, in the home folder).
    pub conversation_bytes: u64,
    /// About how big the pack would be, compressed.
    pub pack_bytes: u64,
    /// The repo's git objects: what a clone on the target would take, about.
    pub repo_bytes: u64,
}

/// The source's answer to [`Command::MoveSurvey`]: what it found, and what the target needs to
/// judge the move.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MoveSurvey {
    pub findings: Vec<CheckFinding>,
    /// `owner/repo` when the remote is on GitHub.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub github: Option<String>,
    /// The checked-out branch; `None` when HEAD is detached.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// That branch's upstream (`origin/main`), when it has one. Unset by older agents.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    /// The name of the Claude Code worktree (`.claude/worktrees/<name>`) the session is in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// Unset when the source could not tell.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimate: Option<MoveEstimate>,
    /// The git ways as the source sees them (asked for with [`Command::MoveSurvey`]'s `git`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git: Option<GitSurvey>,
}

/// One agent's report of its side of one move, in [`MachineReport::moves`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MoveProgress {
    pub move_id: String,
    pub session_id: String,
    pub side: MoveSide,
    pub step: MoveStep,
    /// Progress for people (`fetching 40%`); never prompt or transcript content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Set by the source once it uploaded the pack.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack: Option<PackRef>,
    /// Files the move left out (secrets, what `.pooltime/move` leaves, links), at most 50,
    /// biggest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<Skipped>,
    /// The target started the session's Claude Code job (it needs stopping to abort).
    #[serde(default)]
    pub started_job: bool,
    /// Source, done: its cleanup gave up and the session's old copy (its stopped job) is still
    /// there; reported until it is gone. The server keeps the target as the session's holder
    /// meanwhile.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub kept: bool,
    /// Target: the commits did not come over ssh nor from the git remote; it waits for the
    /// source to put them on the git remote ([`Command::MoveGitPush`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub git_ask: bool,
    /// Source: what it did when asked to put the commits on the git remote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_pushed: Option<GitPushed>,
}

/// A session's move as the server and views see it ([`SessionInfo::moving`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Moving {
    pub move_id: String,
    /// The machine it moves to.
    pub to: String,
    /// The machine it moves from.
    pub from: String,
    pub step: MoveStep,
    /// Progress or a warning for people (`cloning 40%`, `schedule not restored`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// RFC 3339 time the move was asked for.
    pub started_at: String,
}

/// A move's id: `m` and sixteen lowercase hex digits.
pub fn valid_move_id(s: &str) -> bool {
    s.len() == 17
        && s.starts_with('m')
        && s[1..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// What an agent says of an image that it takes from nobody, whenever it comes. Nothing was sent.
pub const IMAGE_REFUSED: &str = "an image can't be taken";

/// An agent's refusal of a [`Command::Reply`] for a question dialog that is not in the transcript: the
/// text would close it with only the first of its questions answered, and no hook waits beside it that
/// takes each answer. Nothing was sent.
pub const ONLY_THERE: &str = "these questions can only be answered in the session now";

/// How an agent's answer begins to a command it was running when it stopped: it may have run.
pub const INTERRUPTED: &str = "it was interrupted";

/// An agent's refusal of a [`Command::Reply`] whose dialog is not the one that is open: nothing was
/// sent.
pub const MOVED_ON: &str = "the session has moved on: that dialog is not the one open there";

/// An agent's refusals of a [`Command::Answer`]; nothing went to the session but for
/// [`ANSWER_UNSURE`]. No hook waits for the dialog, which is open: it takes one text.
pub const NO_HOOK: &str = "no hook waits for that dialog";
/// The session is stopped for a move: it runs on another machine next, without its dialog.
pub const STOPPED_FOR_MOVE: &str = "the session takes no answer while it moves";
/// The dialog was answered (or cancelled) in the session, or by an earlier answer.
pub const ANSWERED_FIRST: &str = "that dialog was answered already";
/// How the error begins for answers that don't fit the dialog; what is wrong follows.
pub const BAD_ANSWER: &str = "the answer does not fit the dialog";
/// The hook took it, and the session did not go on in time: it may have the answer.
pub const ANSWER_UNSURE: &str = "the session did not confirm the answer";

/// A command for one agent. Unknown kinds decode to `Unsupported` so an older agent can answer
/// with an error instead of failing to parse.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Command {
    Dispatch {
        repo: String,
        name: String,
        prompt: String,
        #[serde(default)]
        attach: bool,
        /// A folder inside the repo to start in.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subdir: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<PastedImage>,
        /// `claude --bg --model`; older agents ignore it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// The view's own id for this start ([`valid_client_ref`]), echoed in the new session's
        /// [`SessionInfo::client_ref`]; older agents ignore it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_ref: Option<String>,
        /// The profile to start in ([`ProfileInfo::id`]); absent means the agent's default.
        /// An agent that doesn't serve it refuses.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
        /// A GitHub project (`owner/repo`) to clone first when the machine has no `repo`
        /// ([`valid_github_project`]). Only sent to agents listing [`capability::CLONE`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        clone: Option<String>,
        /// Start with no project, in a new folder of the session's own (`repo` is ignored).
        /// Only sent to agents listing [`capability::HOME_FOLDER`].
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        folder: bool,
        /// `claude --bg --effort` ([`valid_effort`], not `default`). Only sent to agents listing
        /// [`capability::SESSION_MODEL`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
    },
    Stop {
        session_id: String,
    },
    Remove {
        session_id: String,
    },
    /// Remove the session only if it is still finished ([`SessionInfo::finished`]) when the agent
    /// looks, and finished when the server saw it finish ([`SessionInfo::finished_at`]), else
    /// answer [`NOT_FINISHED`]: the server's own removal of automated sessions.
    RemoveFinished {
        session_id: String,
        finished_at: u64,
    },
    Pin {
        session_id: String,
        pinned: bool,
    },
    Rename {
        session_id: String,
        name: String,
    },
    /// Set Claude Code's `stateOrder` stamp, which orders sessions inside a group.
    SetOrder {
        session_id: String,
        order: u64,
    },
    /// Send `text` to the session as the user's next message.
    Reply {
        session_id: String,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<PastedImage>,
        /// The dialog it answers (a question or a plan): the id of its call, or an empty text for words that must not
        /// reach a dialog. The agent refuses with [`MOVED_ON`] when another one (or one at all) is
        /// open right before it sends. `None`, or an older agent: sent whatever is open.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dialog: Option<String>,
        /// The sender's own id for these words, the same each time they are sent: they are
        /// delivered once ([`capability::REPLY_ONCE`]; an older agent knows nothing of it).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        send_id: Option<String>,
        /// Sent before under the same `send_id`, first this long ago: it may have arrived, here
        /// or on the machine the session was on.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tried_ms_ago: Option<u64>,
    },
    /// Answer the open question dialog `dialog` (the id of its call) question by question,
    /// through the hook that waits beside it. Refused with [`MOVED_ON`], [`ANSWERED_FIRST`],
    /// [`NO_HOOK`], [`STOPPED_FOR_MOVE`] or [`BAD_ANSWER`]. Only sent to agents listing
    /// [`capability::DIALOG_ANSWERS`].
    Answer {
        session_id: String,
        dialog: String,
        answers: Vec<super::dialog::DialogAnswer>,
        /// Named by `[Image #id]` in an answer's words or note.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<PastedImage>,
        /// As a [`Command::Reply`]'s. [`NO_HOOK`] when it went as one of those already.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        send_id: Option<String>,
        /// As a [`Command::Reply`]'s.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tried_ms_ago: Option<u64>,
        /// The answers as the one text that goes in their place, and that another machine may
        /// have sent before: it is looked for where there is a `tried_ms_ago`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        /// Where no hook waits and the dialog has one question, they go into that dialog as its one
        /// text, or nowhere: for answers that come without a `send_id` and have no reply to go in
        /// their place. An older agent knows nothing of it, and answers [`NO_HOOK`].
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        one_text: bool,
    },
    /// What the session's permission prompts ask that a hook waits beside ([`PermissionPrompt`]).
    /// Only sent for a view, to agents listing [`capability::PROMPT_ANSWERS`].
    Prompts {
        session_id: String,
    },
    /// Allow or deny the open permission prompt `prompt` ([`PermissionPrompt::id`]) this once,
    /// through the hook that waits beside it; `digest` is the one of what the owner was shown.
    /// Refused with [`MOVED_ON`], [`ANSWERED_FIRST`], [`NO_HOOK`], [`STOPPED_FOR_MOVE`] or
    /// [`BAD_ANSWER`]. Only sent for a view, to agents listing [`capability::PROMPT_ANSWERS`].
    AnswerPrompt {
        session_id: String,
        prompt: String,
        digest: String,
        allow: bool,
        /// What the owner has to say to a no.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        words: Option<String>,
    },
    /// Change the model and/or effort the session runs on (`None` keeps; `default` goes back
    /// to the profile's): its restart flags, applied by restarting it (now, or when its turn
    /// ends); a stopped session starts on them with its next message.
    SetModel {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
    },
    /// Send the session's requests on another model and/or effort from the next one on
    /// (`fleet_tune`), without a restart and with its own flags as they are. Refused where the
    /// session runs without the pooltime plugin's hook.
    Tune {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        /// Who asks ([`Tuned::by`]).
        by: String,
    },
    /// Restart the session on the installed Claude Code (now, or when its work ends).
    Respawn {
        session_id: String,
    },
    /// Move a pinned session to position `to` of Claude Code's pin list.
    MovePin {
        session_id: String,
        to: u32,
    },
    /// Send the file at `path` back (base64 in the result's `data`): only under the agent's
    /// repos, repo roots and temp dirs, plus what the transcript of `session_id` (when given)
    /// names in the home folder. Older views send no session. With a session, a path in its
    /// folder that isn't there may open the file the session wrote elsewhere (the result's
    /// `path` says which). With `offset` (and `len`), only that part of the file comes back, and
    /// the result's `size` says how big the whole file is; older agents ignore them and send the
    /// whole file, without `size`.
    ReadFile {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        len: Option<u64>,
    },
    /// Read the session's transcript: its open question, latest text, recent tool calls.
    Peek {
        session_id: String,
        /// Recent tool calls wanted (default 12).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tools: Option<u32>,
        /// Also what it showed lately, and whether each opens ([`pooltime_plugin::Peek::shown`]).
        /// Older agents send none.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        shown: bool,
        /// Also the lines of what the owner said last ([`pooltime_plugin::OwnerWords::lines`]), each
        /// hashed with this. It is made anew for each time and goes nowhere else, as a short line
        /// can be guessed from its hash.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        salt: Option<String>,
    },
    /// A page of the session's transcript ([`crate::fleet::transcript`]): the newest entries
    /// before `before` (default: the end), or the ones from `after` on. `agent_id` reads that
    /// subagent's transcript instead.
    Transcript {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<u64>,
        /// From the first entry written at this time (Unix ms) or later, instead of a position.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
    },
    /// Post the session's new transcript entries from `after` on to
    /// `/fleet/v1/transcript/{session_id}` as they are written, for `lease_secs`; a repeat
    /// extends the lease.
    TranscriptWatch {
        session_id: String,
        after: u64,
        lease_secs: u32,
    },
    /// Files under `dir` (a session's folder) whose path contains `query`, for `@` mentions.
    ListFiles {
        dir: String,
        #[serde(default)]
        query: String,
    },
    /// Rewind the session to an earlier prompt ([`crate::fleet::rewind`]). `mode` is a
    /// [`crate::fleet::rewind::RewindMode`] name, kept a string so a mode an agent does not know
    /// fails that command, not the whole poll.
    Rewind {
        session_id: String,
        message_uuid: String,
        mode: String,
        #[serde(default)]
        force: bool,
        #[serde(default)]
        dry_run: bool,
    },
    /// The prompts the session can be rewound to.
    RewindPoints {
        session_id: String,
    },
    /// Judge a session's stall: a read-only model run in the session's own profile.
    Judge {
        session_id: String,
        stall: StallKind,
        /// The profile's standing rules, as text.
        rules: String,
        care: Care,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// How long the run may take, in seconds; the agent clamps it to 30..=1800 and uses 600
        /// when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_secs: Option<u32>,
        /// How the owner settled past like stalls, from the same profile's record (a newer
        /// server; an older agent ignores them). They show habit, never permission.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        examples: Vec<JudgeExample>,
        /// A question the owner still has listed, which the session's last words don't repeat:
        /// whether it stands is all that is asked (a newer server; an older agent reads the session
        /// as it is).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        earlier: Option<String>,
        /// The issues and documents the question names may be read for it. Not for a profile whose
        /// text is kept nowhere.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        named: bool,
        /// What earlier looks at what the session still has open marked, for the same question to
        /// keep it (a newer server; an older agent marks anew).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        marks: Vec<TodoRead>,
    },
    /// Whether what the assistant would have said matches what the owner said.
    Compare {
        session_id: String,
        question: String,
        owner_text: String,
        would_text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// How long the run may take, in seconds; the agent clamps it to 30..=1800 and uses 600
        /// when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_secs: Option<u32>,
    },
    /// Write where one project of `profile` stands, and what moves in it: a model run in that
    /// profile with no tools, told only what `input` holds.
    Summarise {
        profile: String,
        project: String,
        input: SummaryInput,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// As [`Command::Judge`]'s.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_secs: Option<u32>,
    },
    /// Connect to `127.0.0.1:<port>` (then `[::1]`) and, once connected, dial
    /// `/fleet/v1/tunnels/{id}/agent` and pipe bytes both ways. Refused unless a session here
    /// owns `port`, or `any_port` is asked for and the agent's config allows it.
    OpenTunnel {
        id: String,
        port: u16,
        #[serde(default)]
        any_port: bool,
    },
    /// Dial `/fleet/v1/attach/{id}/agent` and relay a terminal to a view: wait for its `start`
    /// frame, then run `claude attach` for the session it names in a PTY.
    OpenAttach {
        id: String,
    },
    /// Dial `/fleet/v1/ssh/{id}/agent` and run the agent's SSH server on it for one connection
    /// from `from` (`machine <name>` or `view <name>`, as the server authenticated it).
    OpenShell {
        id: String,
        from: String,
    },
    /// Fetch the upload `upload_id` (`GET /fleet/v1/uploads/{id}/content`) into the session's
    /// folder, under `.pooltime-uploads/`, checking `size` and `sha256`; answer the path
    /// relative to that folder in the result's `path`.
    FetchUpload {
        upload_id: String,
        session_id: String,
        name: String,
        size: u64,
        sha256: String,
    },
    /// Source: start moving the session to machine `to`: wind it down, stop it, pack it and
    /// upload the pack. `force` moves it even when it is busy or the target's Claude Code is
    /// older.
    MoveStart {
        move_id: String,
        session_id: String,
        to: String,
        #[serde(default)]
        force: bool,
        /// Copy the files to the target with `rsync` over fleet SSH, the pack only the
        /// fallback: both ends list [`capability::MOVE_RSYNC`] and the target takes shells from
        /// the source.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        rsync: bool,
        /// Move the whole work tree, and ask the session to clean its build output first
        /// ([`capability::MOVE_TREE`]): always set; a start without it (an older server) is
        /// refused.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        tree: bool,
        /// How the commits go ([`capability::MOVE_GIT_SSH`]): always set; a start without it
        /// (an older server) is refused.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        git: Option<GitPlan>,
    },
    /// Source: check, changing nothing, whether the session can move to `to`, and estimate
    /// its size; answered in the result's `move_survey`. Only sent to agents listing
    /// [`capability::MOVE_CHECK`].
    MoveSurvey {
        move_id: String,
        session_id: String,
        to: String,
        /// The files would go with rsync ([`capability::MOVE_RSYNC`]).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        rsync: bool,
        /// The whole work tree would go ([`capability::MOVE_TREE`]).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        tree: bool,
        /// The commits would go with git ([`capability::MOVE_GIT_SSH`]) over these routes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        git: Option<GitRoutes>,
    },
    /// Target: check, changing nothing, whether the session of machine `from` can come here;
    /// answered in the result's `move_check`. Only sent to agents listing
    /// [`capability::MOVE_CHECK`].
    MoveCheck {
        move_id: String,
        session_id: String,
        from: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
        /// The repo (a name from the target's config) the session's project is checked out as.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
        /// A GitHub project (`owner/repo`) to clone first when the target has no `repo`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        clone: Option<String>,
        /// What the source found of its checkout; `None` from a source that can't check.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        survey: Option<MoveSurvey>,
        /// The files would go with rsync, the pack the fallback.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        rsync: bool,
        /// The whole work tree would go ([`capability::MOVE_TREE`]).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        tree: bool,
        /// The commits would go with git ([`capability::MOVE_GIT_SSH`]) over these routes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        git: Option<GitRoutes>,
    },
    /// Target: fetch `pack` (from machine `from`), unpack it for `session_id` and get the
    /// session ready to resume, without starting it.
    MoveUnpack {
        move_id: String,
        session_id: String,
        from: String,
        pack: PackRef,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
        /// The repo (a name from the target's config) the session's project is checked out as.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
        /// A GitHub project (`owner/repo`) to clone first when the target has no `repo`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        clone: Option<String>,
    },
    /// Source: the target could not get the session's commits over ssh nor from the git
    /// remote: put them on the git remote (a temporary branch, commits only), answering in its
    /// report's `git_pushed`. Only sent to agents listing [`capability::MOVE_GIT_SSH`].
    MoveGitPush {
        move_id: String,
    },
    /// Target: the source's answer to [`Command::MoveGitPush`].
    MoveGitPushed {
        move_id: String,
        answer: GitPushed,
    },
    /// Target: start the prepared session.
    MoveGo {
        move_id: String,
    },
    /// Source: the target runs the session; remove the local copy. Target (only one listing
    /// [`capability::MOVE_CLOSE`]): the server saw the session run there; close the move's
    /// record.
    MoveFinish {
        move_id: String,
    },
    /// Either side: give the move up and undo what it did here.
    MoveAbort {
        move_id: String,
        /// Why the server gave the move up (a side's failure), for the session's note; none
        /// for the owner's abort. Older agents ignore it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// The peers on the other machines, replacing the agent's stand-ins; `rev` identifies the
    /// list.
    Peers {
        rev: String,
        peers: Vec<RemotePeer>,
    },
    /// A message from a session on another machine, for one of this machine's sessions:
    /// `line` is the message as one line for its channel. `hop` counts the machines it has
    /// crossed.
    PeerDeliver {
        profile: String,
        to_session: String,
        from_machine: String,
        from_session: String,
        from_name: String,
        hop: u32,
        line: String,
        /// One of pooltime's own notices that is worth starting a sleeping session for; the others
        /// go only to a running one. Means nothing for a session's message, which always is.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        wakes: bool,
    },
    /// What an older server sends for `fleet_fetch` and `fleet_show_app`, removed now that
    /// `pooltime ssh` does both: answered with an error saying so (never sent).
    #[serde(
        alias = "action_fetch",
        alias = "action_receive",
        alias = "action_send",
        alias = "show_app"
    )]
    Retired,
    #[serde(other)]
    Unsupported,
}

impl Command {
    /// Capability an agent must list to receive this command; `None` for `Retired` and
    /// `Unsupported`.
    pub fn capability(&self) -> Option<&'static str> {
        match self {
            // First: agents that take it are newer than every other dispatch capability, and an
            // older one would start the session on its default effort.
            Command::Dispatch {
                effort: Some(_), ..
            } => Some(capability::SESSION_MODEL),
            // Before the others: an older agent would look for a repo named "".
            Command::Dispatch { folder: true, .. } => Some(capability::HOME_FOLDER),
            // Before the others: an agent without it would refuse a repo it has no copy of.
            // Agents that clone are newer than every other dispatch capability.
            Command::Dispatch { clone: Some(_), .. } => Some(capability::CLONE),
            // Before the others: an agent without profiles would start it in its default one.
            Command::Dispatch {
                profile: Some(_), ..
            } => Some(capability::PROFILES),
            Command::Dispatch { model: Some(_), .. } => Some(capability::MODEL),
            Command::Dispatch { images, .. } | Command::Reply { images, .. }
                if !images.is_empty() =>
            {
                Some(capability::IMAGES)
            }
            Command::Dispatch { .. } => Some(capability::DISPATCH),
            Command::Stop { .. } => Some(capability::STOP),
            Command::Remove { .. } => Some(capability::REMOVE),
            Command::RemoveFinished { .. } => Some(capability::REMOVE_FINISHED),
            Command::Pin { .. } => Some(capability::PIN),
            Command::Rename { .. } => Some(capability::RENAME),
            Command::SetOrder { .. } => Some(capability::ORDER),
            Command::Reply { .. } => Some(capability::REPLY),
            Command::Answer { .. } => Some(capability::DIALOG_ANSWERS),
            Command::Prompts { .. } | Command::AnswerPrompt { .. } => {
                Some(capability::PROMPT_ANSWERS)
            }
            Command::SetModel { .. } => Some(capability::SESSION_MODEL),
            Command::Tune { .. } => Some(capability::TUNE),
            Command::Respawn { .. } => Some(capability::RESPAWN),
            Command::MovePin { .. } => Some(capability::PIN),
            Command::ReadFile { .. } => Some(capability::FILES),
            Command::Peek { .. } => Some(capability::PEEK),
            Command::Transcript { at: Some(_), .. } => Some(capability::TRANSCRIPT_AT),
            Command::Transcript { .. } | Command::TranscriptWatch { .. } => {
                Some(capability::TRANSCRIPT)
            }
            Command::ListFiles { .. } => Some(capability::LIST_FILES),
            Command::Rewind { .. } | Command::RewindPoints { .. } => Some(capability::REWIND),
            Command::Judge { .. } | Command::Compare { .. } => Some(capability::JUDGE),
            Command::Summarise { .. } => Some(capability::SUMMARISE),
            Command::OpenTunnel { .. } => Some(capability::TUNNEL),
            Command::OpenAttach { .. } => Some(capability::ATTACH),
            Command::OpenShell { .. } => Some(capability::SSH),
            Command::FetchUpload { .. } => Some(capability::UPLOADS),
            Command::MoveStart { .. }
            | Command::MoveUnpack { .. }
            | Command::MoveGo { .. }
            | Command::MoveFinish { .. }
            | Command::MoveAbort { .. } => Some(capability::MOVE),
            Command::MoveSurvey { .. } | Command::MoveCheck { .. } => Some(capability::MOVE_CHECK),
            Command::MoveGitPush { .. } | Command::MoveGitPushed { .. } => {
                Some(capability::MOVE_GIT_SSH)
            }
            Command::Peers { .. } | Command::PeerDeliver { .. } => Some(capability::PEERS),
            Command::Retired | Command::Unsupported => None,
        }
    }
}

/// A command with its server-assigned id, as handed to an agent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QueuedCommand {
    pub id: String,
    pub command: Command,
}

/// The query of an agent's `GET commands`. `ack` lists, comma-separated, the ids of commands
/// the agent has received; its presence (even empty) asks for acked delivery: commands stay in
/// flight and are handed out again on each poll until acked or answered. An older agent sends
/// no `ack` and gets each command once.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandPoll {
    /// Seconds to wait for a command (long poll).
    pub wait: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ack: Option<String>,
}

impl CommandPoll {
    /// The acked ids; `None` from an agent that does not ack.
    pub fn acks(&self) -> Option<Vec<String>> {
        self.ack.as_deref().map(|a| {
            a.split(',')
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .collect()
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandResult {
    pub ok: bool,
    pub error: Option<String>,
    pub job_id: Option<String>,
    pub session_id: Option<String>,
    /// A file's content, base64 (`ReadFile`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    /// For a [`Command::ReadFile`] of a part of a file (`offset`), the whole file's size in
    /// bytes. Older agents send the whole file and leave it out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// [`Command::Peek`]'s answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peek: Option<pooltime_plugin::Peek>,
    /// [`Command::Prompts`]'s answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompts: Option<Vec<PermissionPrompt>>,
    /// [`Command::Transcript`]'s answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript: Option<super::transcript::TranscriptPage>,
    /// [`Command::ListFiles`]'s answer: paths relative to the folder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<String>>,
    /// [`Command::Rewind`]'s answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rewind: Option<super::rewind::RewindOutcome>,
    /// [`Command::RewindPoints`]'s answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rewind_points: Option<super::rewind::RewindPoints>,
    /// [`Command::Dispatch`]'s new session, as the agent's next report will list it, so the
    /// server lists it at once and a view can open it without waiting for that report. Older
    /// agents leave it out; older servers drop it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionInfo>,
    /// [`Command::Judge`]'s answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub judge: Option<JudgeVerdict>,
    /// [`Command::Compare`]'s answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compare: Option<CompareVerdict>,
    /// [`Command::Summarise`]'s answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<ProjectSummary>,
    /// [`Command::FetchUpload`]'s answer: where the file is, relative to the session's folder.
    /// For [`Command::ReadFile`], the file really read when it is not the one asked for (a name
    /// in the session's folder that the session wrote elsewhere), absolute. Older agents leave
    /// it out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// [`Command::SetModel`]'s and [`Command::Respawn`]'s answer: a [`model_change`] value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_change: Option<String>,
    /// [`Command::Tune`]'s answer: what came of earlier choices, in sentences for the caller. For
    /// the removal of a session that can't be reached, what becomes of it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// [`Command::MoveSurvey`]'s answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub move_survey: Option<MoveSurvey>,
    /// [`Command::MoveCheck`]'s answer: what the target found.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub move_check: Option<Vec<CheckFinding>>,
    /// A [`Command::Dispatch`] that failed while cloning the repo, before anything started: the
    /// server may start the session on another machine. Older agents leave it out.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub clone_failed: bool,
    /// A [`Command::RemoveFinished`] that `claude rm` itself refused (commits on no remote), not
    /// one that couldn't be tried.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub refused: bool,
}

/// A permission prompt that a hook waits beside, as a view is shown it.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PermissionPrompt {
    pub id: String,
    /// Which call it is for, to send back with the answer.
    pub digest: String,
    /// The tool, as Claude Code names it (`Bash`, `mcp__server__tool`).
    pub tool: String,
    /// The whole call, field by field.
    pub input: Vec<PromptField>,
    /// The folder it is made in.
    pub cwd: String,
    /// The kind of subagent that asks (`general-purpose`); `None` for the session itself. The session
    /// shows a subagent's prompt only once somebody opens it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// When it was asked (unix ms).
    pub asked_at: u64,
    /// Whether it can be allowed from a view: only when all of it is shown. Deny always works.
    pub allowable: bool,
    /// Why it can't be.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gap: Option<PromptGap>,
    /// What is easily overlooked in it, though it is all there: [`HINT_BLANK_RUN`],
    /// [`HINT_ODD`], or one that a newer agent knows.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hints: Vec<String>,
    /// Which of `tool`, `cwd` and `agent` have a character that [`HINT_ODD`] is about.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub odd_in: Vec<String>,
    /// The very same call, not long ago.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asked_before: Option<AskedBefore>,
}

/// That a session asked for the same call in the last 10 minutes, as far as the agent knows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AskedBefore {
    /// How often, without this one.
    pub times: u32,
    /// When it was last allowed from a view (unix ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_at: Option<u64>,
}

/// Three blank lines or 40 columns of blanks in a row: what comes after may be out of sight.
pub const HINT_BLANK_RUN: &str = "blank_run";
/// A character that isn't ASCII stands in a word, path or option with ones that are
/// ([`PromptField::odd`]): it may only look like another.
pub const HINT_ODD: &str = "odd_characters";

/// What it asks stays out of logs.
impl std::fmt::Debug for PermissionPrompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PermissionPrompt")
            .field("id", &self.id)
            .field("allowable", &self.allowable)
            .finish_non_exhaustive()
    }
}

/// One field of a call that asks for permission.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PromptField {
    pub name: String,
    /// What it is: a text `5` and the number look the same in `text`.
    #[serde(rename = "type")]
    pub kind: PromptType,
    /// A text as it is, anything else as JSON.
    pub text: String,
    /// How long `text` is, in characters (Unicode scalar values).
    pub length: usize,
    /// How many lines it has: one more than its line ends.
    pub lines: usize,
    /// The characters in `text` that [`HINT_ODD`] is about, 200 at most.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub odd: Vec<OddChar>,
    /// There are more: after those, or in what is masked or cut off.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub odd_more: bool,
    /// `name` has such a character.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub odd_name: bool,
    /// Of a shell's command: the numbers of the lines, from 1, that seem to delete something for
    /// good. A help for the eye: a line that isn't named may still do it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deletes: Vec<usize>,
}

/// One that isn't ASCII among some that are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OddChar {
    /// How many characters (Unicode scalar values) stand before it.
    pub at: usize,
    pub char: char,
}

/// The JSON type of a [`PromptField`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptType {
    #[default]
    String,
    Number,
    Boolean,
    Null,
    Array,
    Object,
}

/// What a [`PermissionPrompt`] lacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptGap {
    /// Something in it looks like a credential and is masked.
    Hidden,
    /// It has characters that don't show, or not as what they are.
    Unseen,
    /// It is too long.
    Cut,
    /// Said by a newer agent.
    #[serde(other)]
    Other,
}

/// `GET /fleet/v1/prompts`'s answer to a machine: the prompts of its sessions
/// ([`SessionInfo::prompt_hooks`]) that the server lists for the owner's views now.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PromptsListed {
    pub ids: Vec<String>,
}

/// `POST /fleet/v1/prompts/counted`, from a machine: a permission prompt of one of its sessions came up,
/// or its owner's answer from a view got in.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PromptCounted {
    pub session_id: String,
    pub kind: super::prompt_kind::Kind,
    /// `None`: it came up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed: Option<bool>,
}

/// How often a kind of permission prompt came up in a project, and what its owner answered from a
/// view. The rest was answered in the session, or not at all.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PromptCount {
    /// As [`SessionInfo::project`] has it.
    pub project: String,
    #[serde(flatten)]
    pub kind: super::prompt_kind::Kind,
    pub asked: u64,
    pub allowed: u64,
    pub denied: u64,
    /// When it came up first, and when it last did or was answered (unix ms).
    pub first_at: u64,
    pub last_at: u64,
}

/// `GET /fleet/v1/prompts/counts`'s answer to a view: by project, the most asked first.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PromptCounts {
    #[serde(default)]
    pub counts: Vec<PromptCount>,
}

/// A dispatch's `client_ref`: 1-64 ASCII letters, digits, `-` or `_`.
pub fn valid_client_ref(r: &str) -> bool {
    (1..=64).contains(&r.len())
        && r.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

impl CommandResult {
    pub fn err(message: impl Into<String>) -> Self {
        CommandResult {
            ok: false,
            error: Some(message.into()),
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// What the view of a decision is built against: every shape there is, as the server sends it.
    #[test]
    fn the_dialogs_the_view_is_built_against_are_on_the_wire_as_they_stand() {
        use crate::fleet::server::assistant::store::AskedOf;
        use serde_json::Value;
        let text = include_str!("../../tests/fixtures/assistant-dialogs.json");
        let all: Value = serde_json::from_str(text).unwrap();
        let mut whose = std::collections::BTreeSet::new();
        let mut seen = 0;
        for i in ["needs_you", "jobs", "more_jobs", "answered", "handled"]
            .iter()
            .flat_map(|l| all[l].as_array().unwrap())
        {
            fn same<T: serde::de::DeserializeOwned + Serialize>(v: &Value, of: &str) {
                if !v[of].is_null() {
                    let read: T = serde_json::from_value(v[of].clone()).unwrap();
                    assert_eq!(serde_json::to_value(read).unwrap(), v[of], "{of}");
                }
            }
            same::<ItemBrief>(i, "brief");
            same::<AskedOf>(i, "asked");
            same::<SinceAsked>(i, "since");
            same::<SaidAt>(i, "answered");
            same::<SaidAt>(i, "later");
            let brief: ItemBrief = serde_json::from_value(i["brief"].clone()).unwrap_or_default();
            for p in &brief.passages {
                let last = p.lines.iter().rposition(|l| l.step.is_some()).unwrap();
                let after = p.lines.iter().position(|l| l.after);
                assert_eq!(after, p.lines.get(last + 1).map(|_| last + 1));
            }
            for q in &brief.dialog {
                whose.insert(serde_json::to_string(&q.whose).unwrap());
                assert!(q.pick.iter().all(|n| *n < q.options.len()), "{q:?}");
                assert!(q.why.is_some() || q.pick.is_empty(), "{q:?}");
            }
            seen += 1;
        }
        assert_eq!((seen, whose.len()), (16, 5), "{whose:?}");
        // What a later version says, or a judge gets wrong, costs nothing else.
        let odd = serde_json::json!({"topic": "T", "dialog": [
            {"question": "Q?", "whose": "a_friend", "basis": "hunch",
             "options": [{"label": "A", "means": "maybe"}]},
            {"question": 5}]});
        let b: ItemBrief = serde_json::from_value(odd).unwrap();
        assert_eq!((b.topic.as_deref(), b.dialog.len()), (Some("T"), 1));
        assert_eq!(b.dialog[0].whose, Whose::MyWording);
        assert_eq!(b.dialog[0].basis, Some(PickBasis::Guess));
        assert_eq!(b.dialog[0].options[0].means, None);
    }

    #[test]
    fn a_verdict_with_or_without_the_brief_parses() {
        let base = serde_json::json!({
            "stall": "question", "verdict": "hold", "ask_type": "none", "reason": "r",
            "rule_cited": false, "confidence": "high", "decision_key": "k",
            "reversible": true, "private": true
        });
        // From an older agent: no brief.
        let v: JudgeVerdict = serde_json::from_value(base.clone()).unwrap();
        assert!(v.brief.is_empty());
        // With it: the six fields at the top level, as the schema has them.
        let mut with = base;
        with["summary"] = "It is done.".into();
        with["recommend_action"] = "reply".into();
        with["recommend_reply"] = "Ship it".into();
        let v: JudgeVerdict = serde_json::from_value(with).unwrap();
        assert_eq!(v.brief.summary.as_deref(), Some("It is done."));
        assert_eq!(v.brief.recommend_reply.as_deref(), Some("Ship it"));
        let back = serde_json::to_value(&v).unwrap();
        assert_eq!(back["recommend_action"], "reply");
        assert!(
            back.get("needs").is_none(),
            "absent fields stay absent: {back}"
        );
    }

    fn held<'a>(suggested: &'a [String], asked: &'a [&'a str]) -> BriefOf<'a> {
        BriefOf {
            held: true,
            suggested,
            asked,
            ask_type: AskType::Direction,
            stall: StallKind::Question,
            reply: None,
            reason: "",
            reversible: true,
            cited: false,
        }
    }

    fn list(of: &[&str]) -> Vec<String> {
        of.iter().map(|s| (*s).to_owned()).collect()
    }

    /// Two steps of the same words stay two, and each line of a passage keeps its own.
    #[test]
    fn steps_are_told_apart_by_their_place() {
        let step = |t: &str| TodoStep {
            text: t.into(),
            from: "message".into(),
            ..TodoStep::default()
        };
        let line = |n: u32, step: Option<u32>| TodoLine {
            n,
            text: format!("line {n}\u{1b}"),
            step,
            ..TodoLine::default()
        };
        let b = ItemBrief {
            job: Some(true),
            todo: ["Press Save", " ", "Reboot it", "Press Save"]
                .map(step)
                .into(),
            passages: vec![TodoPassage {
                from: "message".into(),
                of: 90,
                lines: (0..90).map(|n| line(n + 1, (n < 4).then_some(n))).collect(),
                ..TodoPassage::default()
            }],
            also: vec![TodoAlso::default(); 30],
            todo_read: Some(TodoRead::default()),
            ..ItemBrief::default()
        };
        let t = b.clone().tidy(&held(&[], &[])).unwrap();
        let said: Vec<&str> = t.todo.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(said, ["Press Save", "Reboot it", "Press Save"]);
        let lines = &t.passages[0].lines;
        let steps: Vec<_> = lines[..5].iter().map(|l| l.step).collect();
        assert_eq!(steps, [Some(0), None, Some(1), Some(2), None]);
        assert_eq!((lines.len(), lines[0].text.as_str()), (60, "line 1"));
        assert_eq!(t.also.len(), ItemBrief::ALSO);
        assert_eq!(t.todo_read, b.todo_read);
        // One that has no room left says how much is left out.
        let one = |n| TodoPassage {
            of: n,
            ..b.passages[0].clone()
        };
        let two = ItemBrief {
            passages: vec![one(90), one(7)],
            ..b.clone()
        };
        let t = two.tidy(&held(&[], &[])).unwrap();
        assert_eq!((t.passages[1].of, t.passages[1].lines.len()), (7, 0));
        // No job: nothing of it.
        let b = ItemBrief {
            job: Some(false),
            needs: Some("Pick one".into()),
            ..b
        };
        let t = b.tidy(&held(&[], &[])).unwrap();
        assert!(t.todo.is_empty() && !t.steps_elsewhere() && t.todo_read.is_none());
    }

    /// A long question is told by the sentence that asks, and barred by all of it; but why is never
    /// an act that only the way to the question names.
    #[test]
    fn what_is_needed_is_the_sentence_that_asks() {
        let before = "Background: the spring sale needs three small changes, and only one can go \
                      first. All three are drafts: nothing is wired in, tested or deployed yet, \
                      and each of them stands by itself.";
        let of = |ask: &str| {
            let all = format!("{before} {ask}");
            let b = ItemBrief {
                needs: Some(all.clone()),
                recommend_action: Some("reply".into()),
                recommend_reply: Some("The banner".into()),
                recommend_basis: Some("guess".into()),
                recommend_why: Some("It is seen by all.".into()),
                ..ItemBrief::default()
            };
            let answers = list(&["The banner", "The guide"]);
            b.tidy(&held(&answers, &[all.as_str()])).unwrap()
        };
        let t = of("Which one goes first?");
        assert_eq!(t.needs.as_deref(), Some("Which one goes first?"));
        assert_eq!(t.recommend_reply, None, "barred as before");
        assert_eq!(t.recommend_why.as_deref(), Some("It is seen by all."));
        let t = of("Which one should I deploy first?");
        assert_eq!(t.recommend_reply, None);
        assert_eq!(
            t.recommend_why.as_deref(),
            Some("this deploys, and that can't be undone.")
        );
        let t = of("The old table is deleted then. Shall I go ahead?");
        assert_eq!(t.needs.as_deref(), Some("Shall I go ahead?"));
        assert!(t.recommend_why.unwrap().contains("can't be undone"));
        // Of several, too, and a sentence is not cut before its end.
        let ask = "Which of the three changes for the spring sale should go first, so that the \
                   other two can be built on what is there by the end of this very week?";
        assert!((120..160).contains(&ask.chars().count()));
        let mut b = ItemBrief {
            needs: Some(ask.into()),
            parts: two_parts("One?", "guess"),
            ..ItemBrief::default()
        };
        b.parts[0].ask = format!("{before} {ask}");
        let t = b.tidy(&held(&[], &[])).unwrap();
        assert_eq!(t.needs.as_deref(), Some(ask));
        assert_eq!(t.parts[0].ask, ask);
    }

    #[test]
    fn a_brief_is_tidied_before_it_is_kept() {
        let long = "word ".repeat(80);
        let b = ItemBrief {
            summary: Some(format!("{long}\n\nA second paragraph.")),
            needs: Some("Pick\none.\u{1b}[31m".into()),
            recommend_action: Some("Merge".into()),
            recommend_reply: Some("Region C".into()),
            recommend_why: Some("  ".into()),
            recommend_basis: Some("Habit".into()),
            ..ItemBrief::default()
        };
        let ab = list(&["Region A", "Region B"]);
        let t = b.clone().tidy(&held(&ab, &[])).unwrap();
        let summary = t.summary.unwrap();
        assert!(
            summary.chars().count() <= 180 && summary.ends_with("word…"),
            "{summary}"
        );
        assert!(!summary.contains("second paragraph"));
        assert_eq!(t.needs.as_deref(), Some("Pick one.[31m"));
        assert_eq!(t.recommend_action, None, "not an action it knows");
        assert_eq!(
            t.recommend_reply, None,
            "a held item's reply is one of its answers"
        );
        assert_eq!(t.recommend_why, None);
        assert_eq!(t.recommend_basis.as_deref(), Some("habit"));
        // On a would-reply any reply stands; one of the answers, in any case, on a held one.
        let would = BriefOf {
            held: false,
            ..held(&[], &[])
        };
        let t = b.clone().tidy(&would).unwrap();
        assert_eq!(t.recommend_reply.as_deref(), Some("Region C"));
        let c = list(&["region  c"]);
        let t = b.tidy(&held(&c, &[])).unwrap();
        assert_eq!(t.recommend_reply.as_deref(), Some("Region C"));
        assert_eq!(ItemBrief::default().tidy(&would), None);
    }

    /// Two questions, the first with a pick on `basis`.
    fn two_parts(ask: &str, basis: &str) -> Vec<BriefPart> {
        vec![
            BriefPart {
                label: "Colour".into(),
                ask: ask.into(),
                options: list(&["Green (Recommended)", "Blue"]),
                pick: Some(0),
                basis: Some(basis.into()),
                ..BriefPart::default()
            },
            BriefPart {
                label: "Size".into(),
                ask: "Which size is the badge?".into(),
                options: list(&["Small", "Large"]),
                ..BriefPart::default()
            },
        ]
    }

    #[test]
    fn tidy_cuts_the_new_fields() {
        let b = ItemBrief {
            topic: Some("The badge in the header of the page, as the third drawing has it".into()),
            look_first: Some("the third drawing of the badge in the design folder".into()),
            needs: Some("See ~/work/badge/notes.md for the colours.".into()),
            parts: two_parts("Which colour is it?", "rule"),
            ..ItemBrief::default()
        };
        let t = b.clone().tidy(&held(&[], &[])).unwrap();
        assert_eq!(
            t.topic.as_deref(),
            Some("The badge in the header of the page, as the third drawing…")
        );
        let look = t.look_first.unwrap();
        assert!(look.chars().count() <= 40 && look.ends_with('…'), "{look}");
        assert_eq!(t.needs.as_deref(), Some("See notes.md for the colours."));
        assert_eq!(t.parts[0].options, ["Green", "Blue"], "no mark of its own");
        assert_eq!(t.parts[0].pick, Some(0));
        assert_eq!(t.parts[1].pick, None);
        assert_eq!(t.recommend_action.as_deref(), Some("none"));

        // An answer is never cut: a long one goes, and the pick follows its option.
        let mut long = b.clone();
        long.parts[0].options = vec!["x".repeat(121), "Blue".into(), "Red".into()];
        long.parts[0].pick = Some(1);
        let t = long.clone().tidy(&held(&[], &[])).unwrap();
        assert_eq!(t.parts[0].options, ["Blue", "Red"]);
        assert_eq!((t.parts[0].left_out, t.parts[1].left_out), (1, 0));
        assert_eq!(t.parts[0].pick, Some(0));
        long.parts[0].pick = Some(0);
        assert_eq!(long.tidy(&held(&[], &[])).unwrap().parts[0].pick, None);
        let mut out = b.clone();
        out.parts[0].pick = Some(7);
        assert_eq!(out.tidy(&held(&[], &[])).unwrap().parts[0].pick, None);

        // One question, or one without answers to pick: no parts at all.
        let mut one = b.clone();
        one.parts.truncate(1);
        assert!(one.tidy(&held(&[], &[])).unwrap().parts.is_empty());
        let mut open = b.clone();
        open.parts[1].options.clear();
        assert!(open.tidy(&held(&[], &[])).unwrap().parts.is_empty());
        // And none on what the assistant would answer itself.
        let would = BriefOf {
            held: false,
            ..held(&[], &[])
        };
        assert!(b.tidy(&would).unwrap().parts.is_empty());
    }

    #[test]
    fn tidy_cuts_the_summary_at_a_sentence() {
        let first = "The kettle page has its new photos and the text is in.";
        let b = ItemBrief {
            summary: Some(format!("{first} {}.", "and more ".repeat(30).trim())),
            ..ItemBrief::default()
        };
        let t = b.tidy(&held(&[], &[])).unwrap();
        assert_eq!(t.summary.as_deref(), Some(first));
    }

    fn facts(of: &[(&str, &str)]) -> Vec<BriefFact> {
        let v: Vec<_> = of
            .iter()
            .map(|(state, text)| json!({"state": state, "text": text}))
            .collect();
        serde_json::from_value(v.into()).unwrap()
    }

    #[test]
    fn tidy_cuts_facts_and_writes_the_summary_for_older_views() {
        let long = "The kettle page has nine photos in it, and each of them has a caption under it";
        let b = ItemBrief {
            facts: facts(&[
                ("done", "The photos are in ~/shop/kettles/new."),
                ("later", "The captions\nwait for a price"),
                ("done", "the photos are in new"),
                ("open", "  "),
                ("Blocked", long),
                ("open", "The menu is unchanged"),
                ("open", "One too many"),
            ]),
            ..ItemBrief::default()
        };
        let t = b.tidy(&held(&[], &[])).unwrap();
        let kept: Vec<_> = t.facts.iter().map(|f| (f.state, f.text.as_str())).collect();
        assert_eq!(
            kept,
            [
                (FactState::Done, "The photos are in new"),
                (FactState::Open, "The captions wait for a price"),
                (
                    FactState::Blocked,
                    "The kettle page has nine photos in it, and each of them has a caption…"
                ),
                (FactState::Open, "The menu is unchanged"),
            ]
        );
        assert!(kept[2].1.chars().count() <= ItemBrief::FACT_MAX);
        assert_eq!(
            t.summary.as_deref(),
            Some(
                "The photos are in new. The captions wait for a price. The kettle page has nine \
                 photos in it, and each of them has a caption… The menu is unchanged."
            )
        );
        // One the judge wrote stands.
        let b = ItemBrief {
            summary: Some("The photos are in.".into()),
            facts: t.facts,
            ..ItemBrief::default()
        };
        let t = b.tidy(&held(&[], &[])).unwrap();
        assert_eq!(t.summary.as_deref(), Some("The photos are in."));
        assert_eq!(t.facts.len(), 4);
    }

    #[test]
    fn what_blocks_it_is_the_last_fact_to_go() {
        let of = |v: &[(&str, &str)]| {
            let b = ItemBrief {
                facts: facts(v),
                ..ItemBrief::default()
            };
            let t = b.tidy(&held(&[], &[])).unwrap();
            t.facts.iter().map(|f| f.text.clone()).collect::<Vec<_>>()
        };
        let all = [
            ("done", "One"),
            ("blocked", "Two"),
            ("open", "Three"),
            ("done", "Four"),
            ("open", "Five"),
            ("blocked", "Six"),
        ];
        assert_eq!(of(&all), ["One", "Two", "Three", "Six"]);
        let held_up: Vec<_> = all.iter().map(|(_, t)| ("blocked", *t)).collect();
        assert_eq!(of(&held_up), ["One", "Two", "Three", "Four"]);
    }

    /// A decision that asks two things, with these picks and this why.
    fn two(picks: [Option<usize>; 2], basis: &str, why: &str) -> ItemBrief {
        serde_json::from_value(json!({
            "needs": "Settle both.", "recommend_action": "none", "recommend_why": why,
            "parts": [
                {"label": "Kettle", "ask": "Which kettle leads?",
                 "options": ["Red one", "Blue one"], "pick": picks[0], "basis": basis},
                {"label": "Lid", "ask": "Is the lid on?",
                 "options": ["Yes", "No"], "pick": picks[1], "basis": basis}
            ]
        }))
        .unwrap()
    }

    #[test]
    fn the_why_of_several_questions_says_which_one_it_is_about() {
        let one = [Some(0), None];
        let both = [Some(0), Some(1)];
        for (picks, why, want) in [
            (one, "Kettle: it is brighter.", "Kettle: it is brighter."),
            (one, "It is brighter.", "Kettle: It is brighter."),
            (one, "Red one: it is brighter.", "Kettle: it is brighter."),
            (both, "red one: it is brighter.", "Kettle: it is brighter."),
            // Another name for it, and one whose pick isn't there.
            (
                both,
                "Kettle-lead choice: it is brighter.",
                "Kettle: it is brighter.",
            ),
            (
                one,
                "Kettle: it is no. 1. Lid: it keeps the dust out.",
                "Kettle: it is no. 1.",
            ),
            // About both of them, or nobody knows which.
            (both, "They match the shop.", "They match the shop."),
        ] {
            let t = two(picks, "guess", why).tidy(&held(&[], &[])).unwrap();
            assert_eq!(t.parts.len(), 2);
            assert_eq!(t.recommend_why.as_deref(), Some(want), "{why}");
        }
    }

    /// Whatever is beside a bare yes is read, the other answers to its own question too.
    #[test]
    fn a_bare_yes_to_a_part_is_barred_by_its_other_answers() {
        let with = |other: &str| {
            let mut b = two([None, Some(0)], "guess", "Lid: it is on.");
            b.parts[1].options[1] = other.into();
            b.tidy(&held(&[], &[])).unwrap().parts[1].pick
        };
        assert_eq!(with("No, off"), Some(0));
        assert_eq!(with("No, keep the old table, delete nothing"), None);
    }

    /// The owner's habit, or a like case the judge can't point at, picks nothing that can't be
    /// undone and signs nothing off. A merge is let through: a rule or a past answer may suggest one.
    #[test]
    fn a_like_answer_picks_nothing_that_cant_be_undone() {
        let pick = |basis: &str, cited: bool, ask: &str, option: &str| {
            let mut b = two([None, Some(0)], basis, "Lid: you said so once.");
            b.parts[1].ask = ask.into();
            b.parts[1].options[0] = option.into();
            b.tidy(&BriefOf {
                cited,
                ..held(&[], &[])
            })
            .unwrap()
            .parts[1]
                .pick
                .is_some()
        };
        for (ask, option) in [
            ("Delete the old table?", "Yes"),
            ("What about the old table?", "Wipe it"),
            ("Refund them?", "Yes, all of it"),
            ("Where does it go?", "To production"),
            ("Is the mock signed off?", "Yes"),
            ("What do you say to it?", "Looks good"),
            ("Merge #12 and delete the table?", "Yes"),
        ] {
            assert!(!pick("habit", true, ask, option), "{ask} {option}");
            assert!(!pick("precedent", false, ask, option), "{ask} {option}");
            // A rule, or their own words on this very thing.
            assert!(pick("rule", false, ask, option), "{ask} {option}");
            assert!(pick("precedent", true, ask, option), "{ask} {option}");
        }
        for (ask, option) in [
            ("Merge #12 now?", "Yes, merge it"),
            ("Approve the merge of #12?", "Yes"),
            ("Which side is it on?", "Left"),
        ] {
            assert!(pick("habit", false, ask, option), "{ask} {option}");
        }
        // A bare yes answers what the facts say it does.
        let mut b = two([None, Some(0)], "habit", "Lid: you said so once.");
        b.facts = facts(&[("open", "The old table is deleted on yes")]);
        assert_eq!(b.tidy(&held(&[], &[])).unwrap().parts[1].pick, None);
    }

    /// The same for one reply to all of it; and where the judge says that it can't be undone,
    /// whatever it is called.
    #[test]
    fn a_like_answer_suggests_no_reply_that_cant_be_undone() {
        let says = |basis: &str, cited: bool, reversible: bool, ask: &str, reply: &str| {
            let b = ItemBrief {
                needs: Some("Settle it.".into()),
                recommend_action: Some("reply".into()),
                recommend_reply: Some(reply.into()),
                recommend_basis: Some(basis.into()),
                ..ItemBrief::default()
            };
            let suggested = [reply.to_owned(), "Not yet".to_owned()];
            let b = b.tidy(&BriefOf {
                cited,
                reversible,
                ..held(&suggested, &[ask])
            });
            let b = b.unwrap();
            assert_eq!(b.irreversible, !reversible);
            assert_eq!(b.suggests_grounded(), b.recommend_reply.is_some());
            b.recommend_reply.is_some()
        };
        for (ask, reply) in [
            ("Delete the old table?", "Yes"),
            ("What about the old table?", "Wipe it"),
            ("Is the mock signed off?", "Yes"),
            ("What about the server?", "Turn it off for good"),
        ] {
            for rev in [true, false] {
                assert!(!says("habit", true, rev, ask, reply), "{ask} {reply}");
                assert!(!says("precedent", false, rev, ask, reply), "{ask} {reply}");
                assert!(says("precedent", true, rev, ask, reply), "{ask} {reply}");
                assert!(says("rule", false, rev, ask, reply), "{ask} {reply}");
            }
        }
        for rev in [true, false] {
            assert!(says("habit", false, rev, "Merge #12 now?", "Yes, merge it"));
            assert_eq!(
                says("habit", false, rev, "Which side is it on?", "Left"),
                rev
            );
        }
    }

    /// A reply that merges is suggested on a like answer, whatever the question it leaves open
    /// names; not one that says yes to that as well.
    #[test]
    fn a_like_answer_still_suggests_a_merge_beside_another_question() {
        let ask = "OK to merge PR #12, and should closing the page remove its draft note?";
        for (reply, kept) in [
            (
                "OK to merge #12. I'll answer the note question later.",
                true,
            ),
            ("Merge #12. Yes to the rest.", false),
            ("Merge #12 and remove the note.", false),
            ("Yes", false),
        ] {
            let b = ItemBrief {
                needs: Some("OK the #12 merge, and decide if closing removes the note.".into()),
                recommend_action: Some("reply".into()),
                recommend_reply: Some(reply.into()),
                recommend_why: Some("You OK'd a like merge today.".into()),
                recommend_basis: Some("habit".into()),
                ..ItemBrief::default()
            };
            let suggested = [reply.to_owned(), "Not yet".to_owned()];
            let b = b.tidy(&held(&suggested, &[ask])).unwrap();
            assert_eq!(b.recommend_reply.is_some(), kept, "{reply}");
            let why = b.recommend_why.unwrap();
            assert_eq!(why.starts_with("You OK'd"), kept, "{reply}: {why}");
        }
    }

    /// A merge with more agreed to beside it, however it is said, needs a rule as the more does.
    #[test]
    fn a_merge_that_agrees_to_more_is_not_suggested_from_a_habit() {
        for (reply, kept) in [
            ("Merge #12", true),
            ("Yes, merge it", true),
            ("Squash and merge", true),
            ("Merge both", false),
            ("Merge it, yes to both", false),
            ("Yes to both, merge first", false),
            ("Merge it and the rest too", false),
            ("Merge #12, go ahead with the rest", false),
            ("Merge #12, then the other", false),
            ("Merge #12 and clean up", false),
            ("Merge and get rid of the branch", false),
            ("Yes, merge and the rest as well", false),
            ("Yes, merge all", false),
            ("Merge it. Same for the other", false),
            ("Merge it. Both, please", false),
        ] {
            let b = ItemBrief {
                needs: Some("Merge #12 and delete the branch?".into()),
                recommend_action: Some("reply".into()),
                recommend_reply: Some(reply.into()),
                recommend_why: Some("You OK'd a like merge today.".into()),
                recommend_basis: Some("habit".into()),
                ..ItemBrief::default()
            };
            let suggested = [reply.to_owned(), "Not yet".to_owned()];
            let asked = ["Merge #12 and delete the branch?"];
            let b = b.tidy(&held(&suggested, &asked)).unwrap();
            assert_eq!(b.recommend_reply.is_some(), kept, "{reply}");
        }
    }

    /// Where a pick was dropped, only what is said of the picks that stay is kept.
    #[test]
    fn the_why_of_a_dropped_pick_goes_with_it() {
        for (why, want) in [
            (
                "It is safe to do. Size: it fills the page.",
                Some("Size: it fills the page."),
            ),
            (
                "Size: it fills the page. Nobody uses the lid.",
                Some("Size: it fills the page."),
            ),
            ("Lid: nobody uses it.", None),
            ("Nobody uses it.", None),
        ] {
            let mut b = two([Some(0), Some(0)], "habit", why);
            b.parts[0].label = "Size".into();
            b.parts[1].ask = "Delete the lid?".into();
            let b = b.tidy(&held(&[], &[])).unwrap();
            assert!(b.parts[0].pick.is_some() && b.parts[1].pick.is_none());
            assert_eq!(b.recommend_why.as_deref(), want, "{why}");
        }
    }

    /// The judge wrote them: it is not asked again for what it left out.
    #[test]
    fn a_brief_of_facts_alone_was_read() {
        let b = ItemBrief {
            facts: facts(&[("open", "The page is up")]),
            ..ItemBrief::default()
        };
        assert!(!b.unread(), "{b:?}");
        assert!(ItemBrief::default().unread());
    }

    #[test]
    fn a_slip_in_a_fact_costs_only_that_fact() {
        let b: ItemBrief = serde_json::from_value(json!({
            "needs": "Pick one.",
            "facts": [{"state": 7, "text": "The page is up"}, "words", {"state": "done"}]
        }))
        .unwrap();
        assert_eq!(b.facts, facts(&[("open", "The page is up")]));
        for odd in [json!(null), json!("words"), json!({"text": "x"})] {
            let b: ItemBrief =
                serde_json::from_value(json!({"needs": "Pick one.", "facts": odd})).unwrap();
            assert_eq!(b.needs.as_deref(), Some("Pick one."));
            assert!(b.facts.is_empty());
        }
    }

    /// What leaves the agent says every fact in the summary too, whole: a server from before
    /// facts screens a guess by it.
    #[test]
    fn a_summary_says_every_fact_to_an_older_server() {
        let mut b = ItemBrief {
            summary: Some("The page is up".into()),
            facts: facts(&[
                ("open", "The old table is deleted on yes."),
                ("done", "The page is up"),
            ]),
            ..ItemBrief::default()
        };
        b.sum_up();
        let once = "The page is up. The old table is deleted on yes.";
        assert_eq!(b.summary.as_deref(), Some(once));
        b.sum_up();
        assert_eq!(b.summary.as_deref(), Some(once));
        let mut none = ItemBrief::default();
        none.sum_up();
        assert_eq!(none.summary, None);
    }

    /// It is what would be sent: half of it would say something else.
    #[test]
    fn a_long_recommended_reply_is_kept_whole_or_not_at_all() {
        let of = |reply: &str| ItemBrief {
            needs: Some("Pick one.".into()),
            ..guess(reply, Some("guess"))
        };
        let long = "The red one, with its lid. ".repeat(40).trim().to_owned();
        assert!(long.chars().count() > 1000);
        let ab = list(&[&long, "The blue one"]);
        let t = of(&long).tidy(&held(&ab, &["Which one?"])).unwrap();
        assert_eq!(t.recommend_reply.as_deref(), Some(long.as_str()));
        let long = long.repeat(2);
        let ab = list(&[&long, "The blue one"]);
        let t = of(&long).tidy(&held(&ab, &["Which one?"])).unwrap();
        assert_eq!(t.recommend_reply, None);
    }

    /// A bare yes says nothing of what it allows: whatever text around it names an act that
    /// can't be undone bars it, however far down the list and however short the reason is.
    #[test]
    fn a_bare_yes_is_barred_by_an_act_in_any_fact() {
        let ab = list(&["Yes", "Not yet"]);
        let texts = [
            "The photos are in",
            "The captions are in",
            "The menu is done",
            "The page is up",
        ];
        let calm: Vec<_> = texts.iter().map(|t| ("done", *t)).collect();
        let yes = |facts_: &[(&str, &str)]| ItemBrief {
            facts: facts(facts_),
            ..guess("Yes", Some("guess"))
        };
        let q = ["Shall I go on?"];
        let t = yes(&calm).tidy(&held(&ab, &q)).unwrap();
        assert!(t.is_guess(), "{t:?}");
        let long = format!("{} and then the old photos are deleted", "word ".repeat(30));
        for act in [
            "The old photos are deleted next",
            "PR #7 merges on a yes",
            &long,
        ] {
            for at in 0..=calm.len() {
                let mut all = calm.clone();
                all.insert(at, ("open", act));
                let t = yes(&all).tidy(&held(&ab, &q)).unwrap();
                assert_eq!(t.recommend_action.as_deref(), Some("none"), "{act} {at}");
                assert_eq!(t.recommend_reply, None);
                // From an agent that says it in the summary, an older server bars it as well.
                let mut b = yes(&all);
                b.sum_up();
                b.facts.clear();
                let t = b.tidy(&held(&ab, &q)).unwrap();
                assert_eq!(t.recommend_action.as_deref(), Some("none"), "{act} {at}");
            }
        }
        // A pick of one of several questions the same.
        let parts = |facts_: Vec<BriefFact>| {
            let mut parts = two_parts("Shall I go on?", "guess");
            parts[0].options = ab.clone();
            ItemBrief {
                facts: facts_,
                parts,
                ..ItemBrief::default()
            }
        };
        let t = parts(facts(&calm)).tidy(&held(&[], &q)).unwrap();
        assert_eq!(t.parts[0].pick, Some(0));
        let t = parts(facts(&[("open", "The old photos are deleted next")]))
            .tidy(&held(&[], &q))
            .unwrap();
        assert_eq!(t.parts[0].pick, None);
        // So does the why, and the answer beside it.
        let b = ItemBrief {
            recommend_why: Some("You merged the last one.".into()),
            ..yes(&calm)
        };
        assert!(!b.tidy(&held(&ab, &q)).unwrap().is_guess());
        let beside = list(&["Yes", "No, don't delete them"]);
        assert!(!yes(&calm).tidy(&held(&beside, &q)).unwrap().is_guess());
    }

    fn guess(reply: &str, basis: Option<&str>) -> ItemBrief {
        ItemBrief {
            recommend_action: Some("reply".into()),
            recommend_reply: Some(reply.into()),
            recommend_why: Some("It matches the other pages.".into()),
            recommend_basis: basis.map(Into::into),
            ..ItemBrief::default()
        }
    }

    #[test]
    fn a_guess_is_kept_only_on_a_held_item_and_only_as_one_of_its_answers() {
        let answers = list(&["Wide", "Narrow"]);
        let of = held(&answers, &["Which layout?"]);
        for basis in [Some("guess"), Some("session"), Some("hunch"), None] {
            let t = guess("Wide", basis).tidy(&of).unwrap();
            assert_eq!(t.recommend_action.as_deref(), Some("guess"), "{basis:?}");
            assert_eq!(t.recommend_reply.as_deref(), Some("Wide"));
            assert!(t.is_guess());
            let t = guess("Neither", basis).tidy(&of).unwrap();
            assert_eq!(t.recommend_action.as_deref(), Some("none"), "{basis:?}");
            assert_eq!(t.recommend_reply, None);
            assert!(!t.is_guess());
        }
        for basis in ["rule", "habit", "precedent"] {
            let t = guess("Wide", Some(basis)).tidy(&of).unwrap();
            assert_eq!(t.recommend_action.as_deref(), Some("reply"));
            assert_eq!(t.recommend_basis.as_deref(), Some(basis));
        }
        // What it would send itself is no guess to agree with.
        let t = guess("Wide", Some("guess")).tidy(&BriefOf { held: false, ..of });
        assert_eq!(t.unwrap().recommend_action.as_deref(), Some("reply"));
    }

    #[test]
    fn a_guess_naming_an_act_that_cant_be_undone_is_dropped() {
        for w in crate::fleet::guess::CANT_UNDO {
            let does = format!("Yes, {w} it");
            let answers = vec!["Go on".to_owned(), does.clone()];
            let asked = format!("Shall I {w} it?");
            // Of a question of policy a payment is no act; of any other it is.
            let held = |s, a| BriefOf {
                ask_type: AskType::None,
                ..held(s, a)
            };
            let none: [String; 0] = [];
            let asks = [asked.as_str()];
            let next = ["What next?"];
            let in_question = guess("Go on", Some("guess")).tidy(&held(&answers, &asks));
            let in_reply = guess(&does, Some("session")).tidy(&held(&answers, &next));
            let mut b = guess("Go on", Some("guess"));
            b.needs = Some(asked.clone());
            let in_needs = b.tidy(&held(&answers, &next));
            for t in [in_question, in_reply, in_needs] {
                let t = t.unwrap();
                assert_eq!(t.recommend_action.as_deref(), Some("none"), "{w}");
                assert_eq!(t.recommend_reply, None, "{w}");
                let want = if *w == "merge" {
                    "merging is yours to decide."
                } else {
                    "can't be undone"
                };
                assert!(t.recommend_why.unwrap().contains(want), "{w}");
            }
            let mut b = ItemBrief {
                parts: two_parts(&asked, "guess"),
                ..ItemBrief::default()
            };
            assert_eq!(
                b.clone().tidy(&held(&none, &[])).unwrap().parts[0].pick,
                None
            );
            b.parts[0].ask = "What next?".into();
            b.parts[0].options[0] = does;
            assert_eq!(
                b.tidy(&held(&none, &[])).unwrap().parts[0].pick,
                None,
                "{w}"
            );
        }
    }

    #[test]
    fn a_guess_is_dropped_by_the_kind_of_decision_whatever_its_words() {
        use AskType::*;
        let answers = list(&["Wide", "Narrow"]);
        let of = held(&answers, &["Which one?"]);
        let kept = |of: &BriefOf| {
            let whole = guess("Wide", Some("guess")).tidy(of).unwrap();
            let parts = ItemBrief {
                parts: two_parts("Which colour?", "guess"),
                ..ItemBrief::default()
            };
            let part = parts.tidy(of).unwrap().parts[0].pick;
            assert_eq!(whole.is_guess(), part.is_some());
            whole.is_guess()
        };
        assert!(kept(&of));
        assert!(kept(&BriefOf {
            ask_type: None,
            ..of
        }));
        for ask_type in [
            Money,
            Public,
            Contact,
            Secrets,
            Destructive,
            Physical,
            RiskyDeploy,
        ] {
            assert!(!kept(&BriefOf { ask_type, ..of }), "{ask_type:?}");
        }
        assert!(!kept(&BriefOf {
            reversible: false,
            ..of
        }));
    }

    #[test]
    fn nothing_unseen_is_signed_off_by_a_guess() {
        let answers = list(&["It is fine", "Changes first"]);
        let mut b = guess("It is fine", Some("guess"));
        b.look_first = Some("the badge drawing".into());
        let t = b.tidy(&held(&answers, &["Is it fine?"])).unwrap();
        assert_eq!(t.recommend_action.as_deref(), Some("none"));
        assert_eq!(
            t.recommend_why.as_deref(),
            Some("look at the badge drawing first.")
        );
        // Of several questions only one the judge says is no sign-off, and that reads as none.
        for (ask, option, sign_off, kept) in [
            ("Which colour?", "Green", Some(false), true),
            ("Which colour?", "Green", None, false),
            ("Which colour?", "Green", Some(true), false),
            ("Is the drawing ready?", "It is", Some(false), false),
            ("What about the drawing?", "Yes", Some(false), false),
            (
                "What about the drawing?",
                "Go ahead with it",
                Some(false),
                false,
            ),
            ("What next?", "Looks good, build it", Some(false), false),
        ] {
            let mut parts = two_parts(ask, "guess");
            parts[0].options[0] = option.into();
            parts[0].sign_off = sign_off;
            let b = ItemBrief {
                look_first: Some("the badge drawing".into()),
                parts,
                ..ItemBrief::default()
            };
            let t = b.clone().tidy(&held(&[], &[])).unwrap();
            assert_eq!(
                t.parts[0].pick.is_some(),
                kept,
                "{ask} {option} {sign_off:?}"
            );
            // With nothing to look at, only the judge's word for a sign-off drops it.
            let mut other = b;
            other.look_first = None;
            let t = other.tidy(&held(&[], &[])).unwrap();
            let reads = option.starts_with("Looks good") || sign_off == Some(true);
            assert_eq!(t.parts[0].pick.is_none(), reads, "{ask} {option}");
        }
        // Nor without the judge saying what to look at, where the words are a sign-off's.
        let t = guess("It is fine", Some("guess"))
            .tidy(&held(&answers, &["Do you sign off the badge?"]))
            .unwrap();
        assert_eq!(t.recommend_action.as_deref(), Some("none"));
    }

    #[test]
    fn a_permission_prompt_is_only_ever_opened() {
        let answers = list(&["Wide", "Narrow"]);
        let of = BriefOf {
            stall: StallKind::Permission,
            ..held(&answers, &["Allow it?"])
        };
        for basis in ["guess", "rule"] {
            let mut b = guess("Wide", Some(basis));
            b.parts = two_parts("Which colour?", basis);
            let t = b.tidy(&of).unwrap();
            assert_eq!(t.recommend_action.as_deref(), Some("open"));
            assert_eq!(t.recommend_reply, None);
            assert!(t.parts.is_empty() && !t.is_guess());
        }
        // One nobody judged says nothing of its own.
        assert_eq!(ItemBrief::default().tidy(&of), None);
    }

    #[test]
    fn one_reply_to_all_of_it_stands_over_questions_without_a_pick() {
        let answers = list(&["Green and small", "Blue and large"]);
        for (basis, action) in [("rule", "reply"), ("guess", "guess")] {
            let mut b = guess("Green and small", Some(basis));
            b.parts = two_parts("Which colour is it?", basis);
            let picked = b.clone().tidy(&held(&answers, &[])).unwrap();
            assert_eq!(picked.parts.len(), 2, "a pick of its own wins");
            assert_eq!(picked.recommend_reply, None);
            b.parts[0].pick = None;
            let t = b.tidy(&held(&answers, &[])).unwrap();
            assert_eq!(t.recommend_action.as_deref(), Some(action));
            assert_eq!(t.recommend_reply.as_deref(), Some("Green and small"));
            assert!(t.parts.is_empty());
        }
        // With no reply left to give, the questions are what there is.
        let mut b = guess("Something else", Some("rule"));
        b.parts = two_parts("Which colour is it?", "rule");
        b.parts[0].pick = None;
        let t = b.tidy(&held(&answers, &[])).unwrap();
        assert_eq!((t.parts.len(), t.recommend_reply), (2, None));
    }

    #[test]
    fn a_guess_from_a_newer_agent_is_no_reply_to_an_older_server() {
        let mut b = guess("Wide", Some("guess"));
        b.mark_guess();
        assert_eq!(b.recommend_action.as_deref(), Some("guess"));
        // The older server knows five actions and drops the rest; what is left is still a
        // guess to a newer view.
        assert!(!ItemBrief::ACTIONS.contains(&"guess"));
        b.recommend_action = None;
        assert!(b.is_guess());
        // A grounded reply keeps its word.
        let mut b = guess("Wide", Some("rule"));
        b.mark_guess();
        assert_eq!(b.recommend_action.as_deref(), Some("reply"));
    }

    #[test]
    fn the_bitwarden_login_never_prints() {
        let l = SecretsLogin {
            client_id: "user.FAKE-ID".into(),
            client_secret: "FAKE-SECRET".into(),
            password: "FAKE-PW".into(),
        };
        let a = SecretsLoginAnswer {
            login: Some(l.clone()),
            updated_ms: 1,
        };
        for shown in [format!("{l:?}"), format!("{a:?}"), format!("{a:#?}")] {
            assert!(!shown.contains("FAKE"), "{shown}");
        }
        let back: SecretsLoginAnswer =
            serde_json::from_str(&serde_json::to_string(&a).unwrap()).unwrap();
        assert_eq!(back, a);
        // An older server's empty answer reads as no login.
        let none: SecretsLoginAnswer = serde_json::from_str("{}").unwrap();
        assert_eq!(none.login, None);
    }

    #[test]
    fn a_judge_without_examples_is_as_before() {
        let j = Command::Judge {
            session_id: "s1".into(),
            stall: StallKind::Offer,
            rules: "r".into(),
            care: Care::Strict,
            model: None,
            timeout_secs: None,
            examples: Vec::new(),
            earlier: None,
            named: false,
            marks: Vec::new(),
        };
        let v = serde_json::to_value(&j).unwrap();
        assert!(!v.to_string().contains("examples"), "{v}");
        let back: Command = serde_json::from_value(v).unwrap();
        assert_eq!(back, j);
    }

    #[test]
    fn a_summary_can_carry_nothing_but_its_two_lines() {
        let s = ProjectSummary {
            overall: Some("a".into()),
            moving: Some("b".into()),
        };
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v, json!({"overall": "a", "moving": "b"}));
        // What else a model or an agent writes is dropped, not kept.
        let s: ProjectSummary = serde_json::from_value(json!({
            "overall": "a", "reply": "yes", "recommend_reply": "yes"
        }))
        .unwrap();
        assert_eq!(serde_json::to_value(&s).unwrap(), json!({"overall": "a"}));
    }

    #[test]
    fn a_summarys_lines_are_plain_short_and_whole() {
        let tidy = |t: &str| {
            let s = ProjectSummary {
                overall: Some(t.into()),
                moving: Some(t.into()),
            };
            let s = s.tidy()?;
            assert_eq!(s.overall, s.moving);
            s.overall
        };
        assert_eq!(
            tidy("  The **cart**\n is\tdone\u{1b}. \u{202e}`#12` waits.\u{200b} ").as_deref(),
            Some("The cart is done. #12 waits.")
        );
        assert_eq!(
            tidy("Notes are in /Users/me/git/shop/notes.md now.").as_deref(),
            Some("Notes are in notes.md now.")
        );
        // A link is no text: its words stay, its address goes.
        for (said, left) in [
            (
                "The [cart page](https://evil.example/x?a=(1)) waits (#12).",
                "The cart page waits (#12).",
            ),
            ("See https://evil.example/pay. It waits.", "See. It waits."),
            ("Open <HTTPS://evil.example> now", "Open now"),
            (
                "At www.evil.example, the cart waits.",
                "At, the cart waits.",
            ),
            (
                "Pay at evil.example/pay, then (evil.example:8080/x) it ships.",
                "Pay at, then it ships.",
            ),
            (
                "The and/or rule of v1.2/v1.3 needs Node.js.",
                "The and/or rule of v1.2/v1.3 needs Node.js.",
            ),
            (
                "It runs on Node.js/Deno, see README.md/CHANGELOG.md and main.rs/lib.rs.",
                "It runs on Node.js/Deno, see README.md/CHANGELOG.md and main.rs/lib.rs.",
            ),
            (
                "Pay at evil.md/pay, evil.net/index.html or evil.rs/#a now",
                "Pay at, or now",
            ),
            ("[ ] The cart [draft] waits.", "[ ] The cart [draft] waits."),
        ] {
            assert_eq!(tidy(said).as_deref(), Some(left));
        }
        assert_eq!(tidy("https://evil.example"), None);
        let two = format!(
            "The cart is built. {}",
            "It waits on a very long story ".repeat(5)
        );
        assert_eq!(tidy(&two).as_deref(), Some("The cart is built."));
        let one = "word ".repeat(40);
        let cut = tidy(&one).unwrap();
        assert!(cut.chars().count() <= ProjectSummary::LINE_MAX, "{cut}");
        assert!(cut.ends_with("word…"), "{cut}");
        assert_eq!(tidy(" \n "), None);
        // Without the first line there is nothing to show.
        let only = ProjectSummary {
            overall: None,
            moving: Some("x".into()),
        };
        assert_eq!(only.tidy(), None);
    }

    #[test]
    fn summarise_round_trips_and_needs_its_own_capability() {
        let cmd = Command::Summarise {
            profile: "claude-work".into(),
            project: "acme/shop-app".into(),
            input: SummaryInput {
                items: vec![SummaryItem {
                    session: "cart".into(),
                    needs: Some("Pick a line.".into()),
                    ..SummaryItem::default()
                }],
                sessions: vec![SummarySession {
                    name: "cart".into(),
                    prs: vec![SummaryPr::default()],
                    ..SummarySession::default()
                }],
                ..SummaryInput::default()
            },
            model: None,
            timeout_secs: None,
        };
        let v = serde_json::to_value(&cmd).unwrap();
        assert_eq!(v["kind"], "summarise");
        assert_eq!(serde_json::from_value::<Command>(v).unwrap(), cmd);
        // Never sent to an agent that only judges.
        assert_eq!(cmd.capability(), Some(capability::SUMMARISE));
    }

    #[test]
    fn judge_and_compare_round_trip_and_need_judge() {
        let j = Command::Judge {
            session_id: "s1".into(),
            stall: StallKind::Offer,
            rules: "r".into(),
            care: Care::Strict,
            model: None,
            timeout_secs: Some(900),
            examples: vec![JudgeExample {
                project: "o/shop".into(),
                stall: "offer".into(),
                days_ago: 3,
                owner: "agreed".into(),
                ..JudgeExample::default()
            }],
            earlier: None,
            named: false,
            marks: Vec::new(),
        };
        let c = Command::Compare {
            session_id: "s1".into(),
            question: "q".into(),
            owner_text: "a".into(),
            would_text: "b".into(),
            model: None,
            timeout_secs: None,
        };
        for cmd in [j, c] {
            let v = serde_json::to_value(&cmd).unwrap();
            assert_eq!(serde_json::from_value::<Command>(v).unwrap(), cmd);
            assert_eq!(cmd.capability(), Some(capability::JUDGE));
        }
        // The timeout is optional on the wire: left out when unset, and an older sender's
        // command decodes without it.
        let v = serde_json::to_value(Command::Compare {
            session_id: "s1".into(),
            question: "q".into(),
            owner_text: "a".into(),
            would_text: "b".into(),
            model: None,
            timeout_secs: None,
        })
        .unwrap();
        assert!(v.get("timeout_secs").is_none());
        let Command::Judge { timeout_secs, .. } = serde_json::from_value(json!({
            "kind": "judge", "session_id": "s1", "stall": "offer", "rules": "", "care": "normal"
        }))
        .unwrap() else {
            panic!("not a judge");
        };
        assert_eq!(timeout_secs, None);
    }

    #[test]
    fn move_commands_round_trip_and_need_move_capability() {
        let pack = PackRef {
            upload_id: "u1".into(),
            size: 1234,
            sha256: "ab".repeat(32),
        };
        let cmds = [
            Command::MoveStart {
                move_id: "m0123456789abcdef".into(),
                session_id: "s1".into(),
                to: "mini-1".into(),
                force: true,
                rsync: true,
                tree: true,
                git: Some(GitPlan {
                    way: GitWay::Fetch,
                    repo: Some("app".into()),
                }),
            },
            Command::MoveUnpack {
                move_id: "m0123456789abcdef".into(),
                session_id: "s1".into(),
                from: "laptop".into(),
                pack,
                name: "fix the bug".into(),
                model: Some("opus".into()),
                profile: None,
                repo: Some("app".into()),
                clone: Some("owner/app".into()),
            },
            Command::MoveGo {
                move_id: "m0123456789abcdef".into(),
            },
            Command::MoveFinish {
                move_id: "m0123456789abcdef".into(),
            },
            Command::MoveAbort {
                move_id: "m0123456789abcdef".into(),
                reason: None,
            },
            Command::MoveAbort {
                move_id: "m0123456789abcdef".into(),
                reason: Some("unpacking failed on mini-1".into()),
            },
        ];
        for cmd in cmds {
            let v = serde_json::to_value(&cmd).unwrap();
            assert!(v["kind"].as_str().unwrap().starts_with("move_"));
            assert_eq!(serde_json::from_value::<Command>(v).unwrap(), cmd);
            assert_eq!(cmd.capability(), Some(capability::MOVE));
        }
        assert_eq!(capability::MOVE, "move");
        // An older server's abort has no reason.
        assert_eq!(
            serde_json::from_value::<Command>(serde_json::json!(
                {"kind": "move_abort", "move_id": "m0123456789abcdef"}
            ))
            .unwrap(),
            Command::MoveAbort {
                move_id: "m0123456789abcdef".into(),
                reason: None,
            }
        );
        // Optional fields are left out when unset, and `force` may be missing.
        let v = serde_json::to_value(Command::MoveUnpack {
            move_id: "m0123456789abcdef".into(),
            session_id: "s1".into(),
            from: "laptop".into(),
            pack: PackRef::default(),
            name: "n".into(),
            model: None,
            profile: None,
            repo: None,
            clone: None,
        })
        .unwrap();
        for key in ["model", "profile", "repo", "clone"] {
            assert!(v.get(key).is_none(), "{key}");
        }
        let Command::MoveStart {
            force, rsync, tree, ..
        } = serde_json::from_value(
            json!({"kind": "move_start", "move_id": "m0123456789abcdef", "session_id": "s1", "to": "mini-1", "deps": true}),
        )
        .unwrap() else {
            panic!("not a move_start");
        };
        assert!(
            !force && !rsync && !tree,
            "an older server's start carries nothing more, and its `deps` is ignored"
        );
    }

    #[test]
    fn the_git_round_trip_commands_need_move_git_ssh() {
        let answer = GitPushed {
            how: GitRemote::Failed,
            note: Some("the git remote takes no push".into()),
        };
        for cmd in [
            Command::MoveGitPush {
                move_id: "m0123456789abcdef".into(),
            },
            Command::MoveGitPushed {
                move_id: "m0123456789abcdef".into(),
                answer: answer.clone(),
            },
        ] {
            let v = serde_json::to_value(&cmd).unwrap();
            assert_eq!(serde_json::from_value::<Command>(v).unwrap(), cmd);
            assert_eq!(cmd.capability(), Some(capability::MOVE_GIT_SSH));
        }
        // A report's git fields are left out when unset, and read back when set.
        let mut p: MoveProgress = serde_json::from_value(json!({
            "move_id": "m0123456789abcdef", "session_id": "s1", "side": "target",
            "step": "unpacking"
        }))
        .unwrap();
        assert!(!p.git_ask && p.git_pushed.is_none());
        let v = serde_json::to_value(&p).unwrap();
        assert!(v.get("git_ask").is_none() && v.get("git_pushed").is_none());
        (p.git_ask, p.git_pushed) = (true, Some(answer));
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(serde_json::from_value::<MoveProgress>(v).unwrap(), p);
        // A way or an answer a newer build has is not known here.
        let w: GitWay = serde_json::from_value(json!("carrier_pigeon")).unwrap();
        assert_eq!(w, GitWay::Unknown);
        let h: GitRemote = serde_json::from_value(json!("carrier_pigeon")).unwrap();
        assert_eq!(h, GitRemote::Unknown);
        assert_eq!(serde_json::to_value(GitWay::Pack).unwrap(), json!("pack"));
    }

    #[test]
    fn move_ids_are_m_and_sixteen_lowercase_hex() {
        assert!(valid_move_id("m0123456789abcdef"));
        for bad in [
            "",
            "m",
            "0123456789abcdef0",
            "m0123456789abcde",
            "m0123456789abcdef0",
            "m0123456789ABCDEF",
            "m0123456789abcdeg",
            "x0123456789abcdef",
            "m0123456789abcd/f",
        ] {
            assert!(!valid_move_id(bad), "{bad}");
        }
    }

    #[test]
    fn old_report_without_moves_parses() {
        let r: MachineReport =
            serde_json::from_value(json!({"machine": "m", "protocol": 1})).unwrap();
        assert!(r.moves.is_empty());
        let v = serde_json::to_value(&r).unwrap();
        assert!(v.get("moves").is_none());
        // A report with a move in flight round-trips.
        let with = MachineReport {
            moves: vec![MoveProgress {
                move_id: "m0123456789abcdef".into(),
                session_id: "s1".into(),
                side: MoveSide::Target,
                step: MoveStep::Cloning,
                detail: Some("fetching".into()),
                error: None,
                pack: None,
                skipped: vec![Skipped {
                    path: "notes/deploy.local.sh".into(),
                    bytes: 9 << 20,
                    why: "a secret".into(),
                }],
                started_job: false,
                kept: false,
                git_ask: false,
                git_pushed: None,
            }],
            ..Default::default()
        };
        let v = serde_json::to_value(&with).unwrap();
        assert_eq!(v["moves"][0]["side"], "target");
        assert_eq!(v["moves"][0]["step"], "cloning");
        assert_eq!(serde_json::from_value::<MachineReport>(v).unwrap(), with);
    }

    #[test]
    fn unknown_move_step_parses_as_unknown() {
        let step: MoveStep = serde_json::from_value(json!("rebasing")).unwrap();
        assert_eq!(step, MoveStep::Unknown);
        let p: MoveProgress = serde_json::from_value(json!({
            "move_id": "m0123456789abcdef", "session_id": "s1", "side": "source",
            "step": "from_the_future", "detail": null, "error": null, "pack": null,
            "skipped": [], "started_job": false
        }))
        .unwrap();
        assert_eq!(p.step, MoveStep::Unknown);
        for (step, wire) in [
            (MoveStep::WindingDown, "winding_down"),
            (MoveStep::CleaningUp, "cleaning_up"),
            (MoveStep::Done, "done"),
        ] {
            assert_eq!(serde_json::to_value(step).unwrap(), json!(wire));
        }
    }

    #[test]
    fn move_checks_tolerate_newer_and_older_peers() {
        // A finding kind from a newer agent, and fields left out by an older one.
        let f: CheckFinding =
            serde_json::from_value(json!({"kind": "rsync_back", "text": "x"})).unwrap();
        assert_eq!((f.kind, f.blocking), (CheckKind::Unknown, false));
        let s: MoveSurvey = serde_json::from_value(json!({})).unwrap();
        assert_eq!(s, MoveSurvey::default());
        let c: Command = serde_json::from_value(
            json!({"kind": "move_check", "move_id": "m0123456789abcdef", "session_id": "s1",
                   "from": "laptop"}),
        )
        .unwrap();
        let Command::MoveCheck { survey, rsync, .. } = &c else {
            panic!("{c:?}")
        };
        assert_eq!((survey, *rsync), (&None, false));
        assert_eq!(c.capability(), Some(capability::MOVE_CHECK));
        // An agent that never heard of them answers that it can't (a server never sends one to
        // an agent not listing `move_check`).
        let old: Command =
            serde_json::from_value(json!({"kind": "move_from_the_future", "move_id": "m1"}))
                .unwrap();
        assert_eq!(old, Command::Unsupported);
        // The git ways: a finding's way, a survey's and a command's routes, all optional.
        let f: CheckFinding =
            serde_json::from_value(json!({"kind": "git_path", "text": "git: x", "way": "fetch"}))
                .unwrap();
        assert_eq!((f.kind, f.way), (CheckKind::GitPath, Some(GitWay::Fetch)));
        let f: CheckFinding = serde_json::from_value(
            json!({"kind": "git_path", "text": "x", "way": "carrier_pigeon"}),
        )
        .unwrap();
        assert_eq!(f.way, Some(GitWay::Unknown));
        assert!(
            serde_json::to_value(CheckFinding::note(CheckKind::Disk, "x"))
                .unwrap()
                .get("way")
                .is_none()
        );
        let s: MoveSurvey = serde_json::from_value(json!({"git": {"on_remote": true}})).unwrap();
        assert_eq!(
            s.git,
            Some(GitSurvey {
                on_remote: true,
                ..GitSurvey::default()
            })
        );
        let Command::MoveCheck { git, .. } = &c else {
            panic!()
        };
        assert_eq!(*git, None);
        // An older server's result has no answer: none, not an error.
        let r: CommandResult = serde_json::from_value(json!({"ok": true})).unwrap();
        assert_eq!((r.move_survey, r.move_check), (None, None));
        assert_eq!(
            serde_json::to_value(MoveStep::Checking).unwrap(),
            json!("checking")
        );
    }

    #[test]
    fn session_info_moving_skipped_when_none() {
        let v = serde_json::to_value(SessionInfo::default()).unwrap();
        assert!(v.get("moving").is_none());
        assert!(v.get("moved_from").is_none());
        // Set, they are known fields: serialised once, not swallowed by or copied into `extra`.
        let s = SessionInfo {
            moving: Some(Moving {
                move_id: "m0123456789abcdef".into(),
                to: "mini-1".into(),
                from: "laptop".into(),
                step: MoveStep::Packing,
                detail: None,
                error: None,
                started_at: "2026-12-19T10:00:00Z".into(),
            }),
            moved_from: Some("laptop".into()),
            ..Default::default()
        };
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["moving"]["step"], "packing");
        assert_eq!(v["moved_from"], "laptop");
        let back: SessionInfo = serde_json::from_value(v).unwrap();
        assert_eq!(back, s);
        assert!(back.extra.is_empty());
    }

    #[test]
    fn unknown_kinds_stay_unsupported() {
        assert_eq!(
            serde_json::from_value::<Command>(json!({"kind": "something_newer"})).unwrap(),
            Command::Unsupported
        );
    }

    #[test]
    fn snapshot_without_assistant_serializes_as_before() {
        assert!(serde_json::to_value(Snapshot::default())
            .unwrap()
            .get("assistant")
            .is_none());
    }

    #[test]
    fn only_none_ask_type_may_be_answered() {
        assert!(!AskType::None.always_ask());
        for t in [
            AskType::Money,
            AskType::Public,
            AskType::Contact,
            AskType::Direction,
            AskType::Secrets,
            AskType::Destructive,
            AskType::Physical,
            AskType::RiskyDeploy,
        ] {
            assert!(t.always_ask(), "{t:?}");
        }
    }

    #[test]
    fn report_answer_without_assistant_is_empty_object() {
        assert_eq!(
            serde_json::to_string(&ReportAnswer::default()).unwrap(),
            "{}"
        );
    }

    #[test]
    fn command_result_without_judge_or_compare_serializes_as_before() {
        let v = serde_json::to_value(CommandResult::default()).unwrap();
        assert!(v.get("judge").is_none() && v.get("compare").is_none());
    }

    #[test]
    fn judge_verdict_decodes_with_only_required_fields() {
        let v: JudgeVerdict = serde_json::from_value(json!({
            "stall": "loose_ends",
            "verdict": "reply",
            "ask_type": "none",
            "reason": "owner always says yes",
            "confidence": "high",
            "decision_key": "k1"
        }))
        .unwrap();
        assert_eq!(v.stall, StallKind::LooseEnds);
        assert_eq!(v.ask_type, AskType::None);
        assert!(v.reply.is_none() && v.steps.is_empty() && v.suggested_answers.is_empty());
        assert!(!v.rule_cited && !v.reversible && !v.private);
    }

    #[test]
    fn assistant_brief_round_trips_with_levels() {
        let brief = AssistantBrief {
            version: 3,
            needs_you: 2,
            judging: vec!["s1".into()],
            paused: true,
            levels: BTreeMap::from([("s1".to_string(), Level::Shadow)]),
        };
        let snap = Snapshot {
            assistant: Some(brief.clone()),
            ..Snapshot::default()
        };
        let v = serde_json::to_value(&snap).unwrap();
        assert_eq!(v["assistant"]["levels"]["s1"], "shadow");
        assert_eq!(
            serde_json::from_value::<Snapshot>(v).unwrap().assistant,
            Some(brief)
        );
    }

    #[test]
    fn report_answer_carries_machine_assistant() {
        let answer = ReportAnswer {
            machine: Some("mini-1".into()),
            update: None,
            inference_relay: false,
            inference_relay_urls: Vec::new(),
            automated: Vec::new(),
            cleanup: Some(CleanupTimes::default()),
            assistant: Some(MachineAssistant {
                needs_you: BTreeMap::from([("claude-work".to_string(), 1)]),
                paused: false,
                sessions: BTreeMap::from([(
                    "s1".to_string(),
                    SessionSetting {
                        level: Level::Safe,
                        care: Care::Relaxed,
                    },
                )]),
            }),
        };
        let v = serde_json::to_value(&answer).unwrap();
        assert_eq!(v["assistant"]["sessions"]["s1"]["care"], "relaxed");
        assert_eq!(serde_json::from_value::<ReportAnswer>(v).unwrap(), answer);
    }

    #[test]
    fn assistant_capabilities_are_named() {
        assert_eq!(capability::JUDGE, "judge");
        assert_eq!(capability::JUDGE_FACTS, "judge_facts");
        assert_eq!(capability::JUDGE_EARLIER, "judge_earlier");
        assert_eq!(capability::SUMMARISE, "summarise");
        assert_eq!(server_capability::ASSISTANT, "assistant");
    }

    #[test]
    fn unknown_session_fields_pass_through_a_round_trip() {
        let mut v = serde_json::to_value(sample_session()).unwrap();
        v["future_field"] = json!({"x": 1});
        let s: SessionInfo = serde_json::from_value(v).unwrap();
        let back = serde_json::to_value(&s).unwrap();
        assert_eq!(back["future_field"], json!({"x": 1}));
        assert_eq!(back["name"], "fleet-test");
    }

    fn sample_session() -> SessionInfo {
        SessionInfo {
            session_id: "37278fab-6544-44f4-a1e2-d4f49131c001".into(),
            job_id: "37278fab".into(),
            name: "fleet-test".into(),
            cwd: "/Users/x/repo".into(),
            kind: "background".into(),
            state: SessionState::Blocked,
            status: Some(SessionStatus::Waiting),
            waiting_for: Some("input".into()),
            started_at: Some(1796073776760),
            detail: Some("editing".into()),
            needs: Some("which file?".into()),
            pr: Some(PrBadge {
                number: 7,
                url: "https://example.test/pr/7".into(),
                state: "open".into(),
            }),
            color: Some("blue".into()),
            worktree_branch: Some("feat/x".into()),
            degraded: false,
            ..SessionInfo::default()
        }
    }

    #[test]
    fn a_file_request_from_an_older_view_has_no_session() {
        let old: Command =
            serde_json::from_value(json!({"kind": "read_file", "path": "/a.md"})).unwrap();
        assert_eq!(
            old,
            Command::ReadFile {
                path: "/a.md".into(),
                session_id: None,
                offset: None,
                len: None,
            }
        );
        // Without a session the command is what older agents know, word for word.
        assert_eq!(
            serde_json::to_value(&old).unwrap(),
            json!({"kind": "read_file", "path": "/a.md"})
        );
        let new = Command::ReadFile {
            path: "/a.md".into(),
            session_id: Some("s-1".into()),
            offset: None,
            len: None,
        };
        let v = serde_json::to_value(&new).unwrap();
        assert_eq!(v["session_id"], "s-1");
        assert_eq!(serde_json::from_value::<Command>(v).unwrap(), new);
        // A part of a file: older agents ignore the fields and send it whole.
        let part = Command::ReadFile {
            path: "/a.mp4".into(),
            session_id: None,
            offset: Some(4),
            len: Some(8),
        };
        let v = serde_json::to_value(&part).unwrap();
        assert_eq!(
            v,
            json!({"kind": "read_file", "path": "/a.mp4", "offset": 4, "len": 8})
        );
        assert_eq!(serde_json::from_value::<Command>(v).unwrap(), part);
        // The answer's size is left out when there is none, and older views ignore it.
        let r = CommandResult {
            ok: true,
            size: Some(12),
            ..Default::default()
        };
        assert_eq!(serde_json::to_value(&r).unwrap()["size"], 12);
        assert!(serde_json::to_value(CommandResult::default())
            .unwrap()
            .get("size")
            .is_none());
    }

    #[test]
    fn an_unknown_role_is_heavy() {
        let role = |s: &str| serde_json::from_str::<MachineRole>(s).unwrap();
        assert_eq!(role(r#""light""#), MachineRole::Light);
        assert_eq!(role(r#""heavy""#), MachineRole::Heavy);
        assert_eq!(role(r#""gpu-box""#), MachineRole::Heavy);
        assert_eq!(MachineRole::default(), MachineRole::Heavy);
        let r: MachineReport =
            serde_json::from_value(serde_json::json!({"machine": "m", "role": "turbo"})).unwrap();
        assert_eq!(r.role, Some(MachineRole::Heavy));
    }

    #[test]
    fn location_parses_unknown_as_remote() {
        let loc = |s: &str| serde_json::from_str::<MachineLocation>(s).unwrap();
        assert_eq!(loc(r#""local""#), MachineLocation::Local);
        assert_eq!(loc(r#""remote""#), MachineLocation::Remote);
        assert_eq!(loc(r#""moon""#), MachineLocation::Remote);
        assert_eq!(MachineLocation::default(), MachineLocation::Remote);
        assert_eq!(MachineLocation::Local.as_str(), "local");
        assert_eq!(MachineLocation::Remote.as_str(), "remote");
    }

    #[test]
    fn report_without_location_is_remote() {
        let r: MachineReport = serde_json::from_value(serde_json::json!({"machine": "m"})).unwrap();
        assert_eq!(r.location, None);
        assert_eq!(effective_location(&r), MachineLocation::Remote);
        let r: MachineReport =
            serde_json::from_value(serde_json::json!({"machine": "m", "location": "local"}))
                .unwrap();
        assert_eq!(effective_location(&r), MachineLocation::Local);
        let none = serde_json::to_value(&MachineReport {
            machine: "m".into(),
            ..Default::default()
        })
        .unwrap();
        assert!(none.get("location").is_none());
    }

    #[test]
    fn report_round_trips() {
        let report = MachineReport {
            update: None,
            moves: vec![],
            peers: Vec::new(),
            peers_rev: None,
            ssh_host_key: Some("ssh-ed25519 AAAAC3NzaFake".into()),
            ssh_allow_from: vec!["laptop".into()],
            ssh_open: Some(1),
            protocol: PROTOCOL_VERSION,
            machine: "mini-1".into(),
            host: "mini-1.local".into(),
            user: "x".into(),
            cc_version: Some("2.1.33".into()),
            ssh: Some("x@mini-1.local".into()),
            claude_cmd: Some("claude".into()),
            capabilities: vec!["dispatch".into(), "stop".into()],
            profiles: vec![],
            role: Some(MachineRole::Light),
            location: Some(MachineLocation::Local),
            capacity: Some(5),
            repos: vec![Repo {
                name: "app".into(),
                path: "/Users/x/app".into(),
                project: None,
            }],
            load: Load {
                cores: 8,
                load1: Some(1.5),
                mem_free: Some(0.9),
                swap_used_mb: Some(0.0),
                custom: Some(3.0),
                mem_pressure: Some(false),
                usage: Some(Usage {
                    cores: 5.5,
                    secs: 60,
                    other_cores: 1.5,
                    groups: vec![UsageGroup {
                        kind: "emulator".into(),
                        detail: Some("pixel".into()),
                        project: Some("app".into()),
                        worktree: Some("a".into()),
                        session: Some("s1".into()),
                        cores: 4.0,
                        mem_bytes: 3 << 30,
                        procs: 1,
                        pid: 42,
                        age_secs: 600,
                        device: Some("81124D84".into()),
                        shared_with: vec!["s-2".into()],
                        left_behind: true,
                        attached: false,
                        warning: Some("draws on the CPU".into()),
                    }],
                }),
            },
            sessions: vec![sample_session()],
            resources: Resources {
                disk_free_bytes: Some(50 << 30),
                disk_total_bytes: Some(500 << 30),
                mem_total_bytes: Some(16 << 30),
                worktrees: vec![WorktreeInfo {
                    repo: "app".into(),
                    path: "/Users/x/app/.wt/a".into(),
                    branch: Some("feat/a".into()),
                    bytes: Some(1 << 20),
                    merged: true,
                    idle_secs: Some(90_000),
                    removable: true,
                    ..Default::default()
                }],
                cleaned: vec![Cleanup {
                    at: 1_796_073_776_760,
                    path: "/Users/x/app/.wt/b".into(),
                    bytes: 4096,
                    reason: "merged, clean, idle 2d".into(),
                }],
                reclaimable_bytes: Some(1 << 20),
                disk_use: vec![DiskUse {
                    name: "Gradle".into(),
                    bytes: 20 << 30,
                    trimmed: true,
                }],
                commands: vec![CommandInfo {
                    name: "deploy".into(),
                    kind: "skill".into(),
                    description: "Ship it".into(),
                    repo: Some("app".into()),
                }],
                share: Some(ShareStatus {
                    dir: "/mnt/claude".into(),
                    online: true,
                    linked: 4,
                    ..Default::default()
                }),
                secrets_login: Some(SecretsLoginStatus {
                    state: "own".into(),
                    takes: false,
                    problem: Some("kept its own".into()),
                    note: Some("a note".into()),
                    pending: true,
                }),
            },
            pooltime_version: Some("1.4.0".into()),
            max_sessions: Some(4),
        };
        let text = serde_json::to_string(&report).unwrap();
        assert_eq!(
            serde_json::from_str::<MachineReport>(&text).unwrap(),
            report
        );
    }

    #[test]
    fn wire_names_are_snake_case() {
        let v = serde_json::to_value(sample_session()).unwrap();
        assert_eq!(v["session_id"], "37278fab-6544-44f4-a1e2-d4f49131c001");
        assert_eq!(v["state"], "blocked");
        assert_eq!(v["status"], "waiting");
        assert_eq!(v["worktree_branch"], "feat/x");
    }

    #[test]
    fn fleet_session_flattens_info() {
        let fs = FleetSession {
            machine: "m".into(),
            info: sample_session(),
            offline_since: None,
            placement: None,
        };
        let v = serde_json::to_value(&fs).unwrap();
        assert_eq!(v["machine"], "m");
        assert_eq!(v["job_id"], "37278fab");
        assert_eq!(serde_json::from_value::<FleetSession>(v).unwrap(), fs);
    }

    #[test]
    fn commands_round_trip_with_kind_tag() {
        for cmd in [
            Command::Dispatch {
                repo: "app".into(),
                name: "n".into(),
                prompt: "p".into(),
                attach: true,
                subdir: Some("backend".into()),
                images: vec![],
                model: Some("opus".into()),
                client_ref: Some("v1-7".into()),
                profile: None,
                clone: None,
                folder: false,
                effort: None,
            },
            Command::Stop {
                session_id: "s".into(),
            },
            Command::Remove {
                session_id: "s".into(),
            },
            Command::Rename {
                session_id: "s".into(),
                name: "n".into(),
            },
            Command::SetOrder {
                session_id: "s".into(),
                order: 1_796_109_369_097,
            },
            Command::Reply {
                session_id: "s".into(),
                text: "t".into(),
                images: vec![],
                dialog: None,
                send_id: None,
                tried_ms_ago: None,
            },
        ] {
            let v = serde_json::to_value(&cmd).unwrap();
            assert!(v["kind"].is_string());
            assert_eq!(serde_json::from_value::<Command>(v).unwrap(), cmd);
        }
    }

    /// What a reply is sent with since, an agent of before it does not know: it takes the rest.
    #[test]
    fn a_replys_id_is_left_out_without_one_and_passed_over_by_older_agents() {
        let reply = |id: Option<&str>, ago| Command::Reply {
            session_id: "s".into(),
            text: "t".into(),
            images: vec![],
            dialog: None,
            send_id: id.map(Into::into),
            tried_ms_ago: ago,
        };
        let v = serde_json::to_value(reply(None, None)).unwrap();
        assert_eq!(v, json!({"kind": "reply", "session_id": "s", "text": "t"}));
        let mut v = serde_json::to_value(reply(Some("a-1"), Some(5))).unwrap();
        assert_eq!(
            (&v["send_id"], &v["tried_ms_ago"]),
            (&json!("a-1"), &json!(5))
        );
        // As these two are to an older agent.
        v["of_a_later_version"] = json!(true);
        let back: Command = serde_json::from_value(v).unwrap();
        assert_eq!(back, reply(Some("a-1"), Some(5)));
    }

    #[test]
    fn new_session_commands_have_wire_kinds_and_capabilities() {
        let cmd = Command::SetOrder {
            session_id: "s".into(),
            order: 5,
        };
        assert_eq!(serde_json::to_value(&cmd).unwrap()["kind"], "set_order");
        assert_eq!(cmd.capability(), Some("order"));
        let rename = Command::Rename {
            session_id: "s".into(),
            name: "n".into(),
        };
        assert_eq!(rename.capability(), Some("rename"));
        let reply = Command::Reply {
            session_id: "s".into(),
            text: "t".into(),
            images: vec![],
            dialog: None,
            send_id: None,
            tried_ms_ago: None,
        };
        assert_eq!(reply.capability(), Some("reply"));
        assert!(!serde_json::to_string(&reply).unwrap().contains("images"));
        // With a pasted image it needs an agent that takes images, and the image travels.
        let img = PastedImage {
            id: 1,
            ext: "png".into(),
            data: "aGk=".into(),
        };
        let reply = Command::Reply {
            session_id: "s".into(),
            text: "[Image #1] this".into(),
            images: vec![img.clone()],
            dialog: None,
            send_id: None,
            tried_ms_ago: None,
        };
        assert_eq!(reply.capability(), Some("images"));
        let back: Command = serde_json::from_str(&serde_json::to_string(&reply).unwrap()).unwrap();
        assert_eq!(back, reply);
        let dispatch = Command::Dispatch {
            repo: "r".into(),
            name: "n".into(),
            prompt: "[Image #1]".into(),
            attach: false,
            subdir: None,
            images: vec![img],
            model: None,
            client_ref: None,
            profile: None,
            clone: None,
            folder: false,
            effort: None,
        };
        assert_eq!(dispatch.capability(), Some("images"));
    }

    #[test]
    fn unknown_command_kind_is_unsupported() {
        let cmd: Command =
            serde_json::from_value(json!({"kind": "move_out", "session_id": "s", "bundle": 1}))
                .unwrap();
        assert_eq!(cmd, Command::Unsupported);
        assert_eq!(cmd.capability(), None);
    }

    #[test]
    fn unknown_fields_and_values_are_tolerated() {
        let report: MachineReport = serde_json::from_value(json!({
            "machine": "m",
            "future_field": [1, 2],
            "sessions": [{
                "session_id": "s", "state": "hibernating", "status": "dozing", "extra": true
            }],
            "load": {"cores": 4, "gpu": 0.5}
        }))
        .unwrap();
        assert_eq!(report.sessions[0].state, SessionState::Unknown);
        assert_eq!(report.sessions[0].status, Some(SessionStatus::Unknown));
        assert_eq!(report.load.cores, 4);
        assert!(report.capabilities.is_empty());
    }

    #[test]
    fn activity_is_optional_and_unknown_kinds_are_tolerated() {
        // An older agent: no activity field.
        let s: SessionInfo =
            serde_json::from_value(json!({"session_id": "s", "state": "working"})).unwrap();
        assert_eq!(s.activity, None);
        // None is left out, so older views and servers see the same JSON as before.
        assert!(serde_json::to_value(&s).unwrap().get("activity").is_none());
        let s: SessionInfo = serde_json::from_value(json!({
            "session_id": "s", "state": "working",
            "activity": {"kind": "scheduled", "label": "next wake-up daily 08:17",
                         "wake": "17 8 * * *", "since": 5, "future": 1}
        }))
        .unwrap();
        let a = s.activity.clone().unwrap();
        assert_eq!(a.kind, ActivityKind::Scheduled);
        assert_eq!(a.wake.as_deref(), Some("17 8 * * *"));
        assert_eq!(a.since, Some(5));
        let back = serde_json::to_value(&s).unwrap();
        assert_eq!(back["activity"]["kind"], "scheduled");
        let s: SessionInfo = serde_json::from_value(json!({
            "session_id": "s", "activity": {"kind": "hibernating"}
        }))
        .unwrap();
        assert_eq!(s.activity.unwrap().kind, ActivityKind::Unknown);
    }

    #[test]
    fn an_older_build_passes_activity_through_as_an_unknown_field() {
        // What a server or view without `activity` keeps: it lands in `extra` and goes back out.
        let mut extra = serde_json::Map::new();
        extra.insert("activity".into(), json!({"kind": "idle", "label": "idle"}));
        let s = SessionInfo {
            session_id: "s".into(),
            extra,
            ..Default::default()
        };
        let v = serde_json::to_value(&s).unwrap();
        let s: SessionInfo = serde_json::from_value(v).unwrap();
        assert_eq!(s.activity.unwrap().kind, ActivityKind::Idle);
    }

    #[test]
    fn a_board_is_optional_and_its_unknown_fields_pass_through() {
        let s: SessionInfo = serde_json::from_value(json!({"session_id": "s"})).unwrap();
        assert_eq!(s.board, None);
        assert!(serde_json::to_value(&s).unwrap().get("board").is_none());
        let board = json!({
            "title": "shop", "waiting": 2, "version": "0123456789abcdef",
            "path": "/c/jobs/aaaa1111/tmp/board.json", "future": {"x": 1}
        });
        let s: SessionInfo =
            serde_json::from_value(json!({"session_id": "s", "board": board})).unwrap();
        assert_eq!(s.board.as_ref().unwrap().waiting, 2);
        assert_eq!(serde_json::to_value(&s).unwrap()["board"], board);
        // Its text is not for logs.
        assert!(!format!("{s:?}").contains("shop"));
    }

    #[test]
    fn machine_info_from_an_older_server_parses_without_resources() {
        let m: MachineInfo = serde_json::from_value(json!({
            "name": "m", "host": "h", "user": "u", "ssh": null, "claude_cmd": null,
            "cc_version": null, "online": true, "repos": [], "load": {}, "capabilities": []
        }))
        .unwrap();
        assert_eq!(m.resources, Resources::default());
        assert_eq!(m.pooltime_version, None);
    }

    #[test]
    fn peek_command_and_result_round_trip() {
        let cmd = Command::Peek {
            session_id: "s".into(),
            tools: Some(3),
            shown: true,
            salt: None,
        };
        let v = serde_json::to_value(&cmd).unwrap();
        assert_eq!(v["kind"], "peek");
        assert_eq!(cmd.capability(), Some("peek"));
        assert_eq!(serde_json::from_value::<Command>(v).unwrap(), cmd);
        let r = CommandResult {
            ok: true,
            peek: Some(pooltime_plugin::Peek {
                last_text: Some("hi".into()),
                transcript: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["peek"]["last_text"], "hi");
        assert_eq!(serde_json::from_value::<CommandResult>(v).unwrap(), r);
        // Results without a peek look as before.
        assert!(serde_json::to_value(CommandResult::err("x"))
            .unwrap()
            .get("peek")
            .is_none());
    }

    #[test]
    fn dispatch_model_is_optional_on_the_wire() {
        let cmd: Command = serde_json::from_value(
            json!({"kind": "dispatch", "repo": "r", "name": "n", "prompt": "p"}),
        )
        .unwrap();
        assert!(matches!(cmd, Command::Dispatch { model: None, .. }));
        assert_eq!(cmd.capability(), Some("dispatch"));
        let mut v = serde_json::to_value(&cmd).unwrap();
        assert!(v.get("model").is_none());
        v["model"] = json!("haiku");
        assert!(matches!(
            serde_json::from_value::<Command>(v).unwrap(),
            Command::Dispatch { model: Some(m), .. } if m == "haiku"
        ));
        let with_model = Command::Dispatch {
            repo: "r".into(),
            name: "n".into(),
            prompt: "p".into(),
            attach: false,
            subdir: None,
            images: vec![],
            model: Some("haiku".into()),
            client_ref: None,
            profile: None,
            clone: None,
            folder: false,
            effort: None,
        };
        assert_eq!(with_model.capability(), Some("model"));
    }

    #[test]
    fn dispatch_attach_defaults_false() {
        let cmd: Command = serde_json::from_value(
            json!({"kind": "dispatch", "repo": "r", "name": "n", "prompt": "p"}),
        )
        .unwrap();
        assert!(matches!(cmd, Command::Dispatch { attach: false, .. }));
    }

    #[test]
    fn queued_command_and_result_round_trip() {
        let q = QueuedCommand {
            id: "c1".into(),
            command: Command::Stop {
                session_id: "s".into(),
            },
        };
        let v = serde_json::to_value(&q).unwrap();
        assert_eq!(serde_json::from_value::<QueuedCommand>(v).unwrap(), q);
        let r = CommandResult::err("boom");
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(serde_json::from_value::<CommandResult>(v).unwrap(), r);
    }

    fn poll(query: &str) -> CommandPoll {
        let uri: axum::http::Uri = format!("/fleet/v1/commands?{query}").parse().unwrap();
        axum::extract::Query::<CommandPoll>::try_from_uri(&uri)
            .unwrap()
            .0
    }

    #[test]
    fn an_old_agents_poll_has_no_acks_and_a_new_one_lists_them() {
        assert_eq!(poll("wait=25").acks(), None);
        assert_eq!(poll("wait=25&ack=").acks(), Some(vec![]));
        assert_eq!(
            poll("wait=25&ack=c1a-1,c1a-2").acks(),
            Some(vec!["c1a-1".to_string(), "c1a-2".to_string()])
        );
        assert_eq!(poll("ack=c1a-1").wait, 0);
    }

    #[test]
    fn an_old_server_ignores_the_ack_field() {
        // The query an older server parses: only `wait`, unknown fields ignored.
        #[derive(Deserialize)]
        struct OldPoll {
            #[serde(default)]
            wait: u64,
        }
        let uri: axum::http::Uri = "/fleet/v1/commands?wait=25&ack=c1a-1".parse().unwrap();
        let old = axum::extract::Query::<OldPoll>::try_from_uri(&uri)
            .unwrap()
            .0;
        assert_eq!(old.wait, 25);
        // And the JSON form round-trips both ways.
        let new: CommandPoll = serde_json::from_value(json!({"wait": 5})).unwrap();
        assert_eq!(new.ack, None);
        let v = serde_json::to_value(CommandPoll {
            wait: 5,
            ack: Some("c1".into()),
        })
        .unwrap();
        assert_eq!(v, json!({"wait": 5, "ack": "c1"}));
    }

    #[test]
    fn a_dispatch_ref_and_the_new_session_are_optional_both_ways() {
        // An older agent's decoding: the ref is an unknown field of the variant, ignored.
        #[derive(Deserialize)]
        #[serde(tag = "kind", rename_all = "snake_case")]
        enum OldCommand {
            Dispatch { repo: String },
        }
        let cmd = Command::Dispatch {
            repo: "r".into(),
            name: "n".into(),
            prompt: "p".into(),
            attach: false,
            subdir: None,
            images: vec![],
            model: None,
            client_ref: Some("v1-1".into()),
            profile: None,
            clone: None,
            folder: false,
            effort: None,
        };
        let v = serde_json::to_value(&cmd).unwrap();
        assert_eq!(v["client_ref"], "v1-1");
        let OldCommand::Dispatch { repo } = serde_json::from_value(v).unwrap();
        assert_eq!(repo, "r");
        // A result with the new session round-trips; one without looks as before.
        let r = CommandResult {
            ok: true,
            job_id: Some("37278fab".into()),
            session: Some(sample_session()),
            ..Default::default()
        };
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["session"]["job_id"], "37278fab");
        assert_eq!(serde_json::from_value::<CommandResult>(v).unwrap(), r);
        assert!(serde_json::to_value(CommandResult::default())
            .unwrap()
            .get("session")
            .is_none());
        assert!(serde_json::to_value(sample_session())
            .unwrap()
            .get("client_ref")
            .is_none());
    }

    #[test]
    fn session_profile_fields_round_trip_and_are_omitted_when_none() {
        let plain = serde_json::to_value(sample_session()).unwrap();
        for k in ["profile", "profile_label", "attach_cmd"] {
            assert!(plain.get(k).is_none(), "{k} omitted when none");
        }
        let s = SessionInfo {
            profile: Some("claude-work".into()),
            profile_label: Some("Work".into()),
            attach_cmd: Some("env CLAUDE_CONFIG_DIR=/p/.claude-work claude".into()),
            ..sample_session()
        };
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["profile"], "claude-work");
        assert_eq!(v["profile_label"], "Work");
        assert!(v["attach_cmd"].as_str().unwrap().contains(".claude-work"));
        let back: SessionInfo = serde_json::from_value(v).unwrap();
        assert_eq!(back, s);
        assert!(
            back.extra.is_empty(),
            "known fields, not pass-through extras"
        );
    }

    #[test]
    fn old_dispatch_json_without_profile_parses_as_none() {
        let cmd: Command = serde_json::from_value(
            json!({"kind": "dispatch", "repo": "r", "name": "n", "prompt": "p"}),
        )
        .unwrap();
        assert!(matches!(cmd, Command::Dispatch { profile: None, .. }));
        assert!(serde_json::to_value(&cmd).unwrap().get("profile").is_none());
    }

    #[test]
    fn a_dispatch_that_clones_goes_only_to_agents_that_clone() {
        let cmd = |clone: Option<&str>| Command::Dispatch {
            repo: "acme/app".into(),
            name: "n".into(),
            prompt: "p".into(),
            attach: false,
            subdir: None,
            images: vec![],
            model: None,
            client_ref: None,
            profile: Some("claude-work".into()),
            clone: clone.map(Into::into),
            folder: false,
            effort: None,
        };
        assert_eq!(cmd(Some("acme/app")).capability(), Some(capability::CLONE));
        assert_eq!(cmd(None).capability(), Some(capability::PROFILES));
        let v = serde_json::to_value(cmd(None)).unwrap();
        assert!(v.get("clone").is_none(), "older agents never see it");
        let v = serde_json::to_value(cmd(Some("acme/app"))).unwrap();
        assert_eq!(v["clone"], "acme/app");
    }

    #[test]
    fn dispatch_with_profile_requires_profiles_capability() {
        let cmd = |profile: Option<&str>, model: Option<&str>| Command::Dispatch {
            repo: "r".into(),
            name: "n".into(),
            prompt: "p".into(),
            attach: false,
            subdir: None,
            images: vec![],
            model: model.map(Into::into),
            client_ref: None,
            profile: profile.map(Into::into),
            clone: None,
            folder: false,
            effort: None,
        };
        assert_eq!(capability::PROFILES, "profiles");
        assert_eq!(
            cmd(Some("claude-work"), None).capability(),
            Some("profiles")
        );
        // An agent serving profiles knows models too; one that doesn't would start it in the
        // wrong profile, so the profile wins.
        assert_eq!(
            cmd(Some("claude-work"), Some("haiku")).capability(),
            Some("profiles")
        );
        assert_eq!(cmd(None, None).capability(), Some("dispatch"));
        let v = serde_json::to_value(cmd(Some("claude-work"), None)).unwrap();
        assert_eq!(v["profile"], "claude-work");
    }

    #[test]
    fn machine_report_without_profiles_parses() {
        let r: MachineReport =
            serde_json::from_value(json!({"protocol": 1, "machine": "m"})).unwrap();
        assert!(r.profiles.is_empty());
        assert!(serde_json::to_value(&r).unwrap().get("profiles").is_none());
        let with = MachineReport {
            profiles: vec![ProfileInfo {
                id: "claude-work".into(),
                label: "Work".into(),
                default: false,
                pooled: true,
                missing: false,
                claude_version: Some("2.1.99".into()),
                commands: vec![CommandInfo {
                    name: "review".into(),
                    kind: "skill".into(),
                    ..Default::default()
                }],
                default_model: None,
            }],
            ..r
        };
        let v = serde_json::to_value(&with).unwrap();
        assert_eq!(v["profiles"][0]["id"], "claude-work");
        assert_eq!(serde_json::from_value::<MachineReport>(v).unwrap(), with);
    }

    #[test]
    fn ports_omitted_when_empty_and_round_trip() {
        let s = SessionInfo {
            session_id: "s".into(),
            ..Default::default()
        };
        assert!(serde_json::to_value(&s).unwrap().get("ports").is_none());
        let s = SessionInfo {
            ports: vec![PortInfo {
                port: 5173,
                process: "node".into(),
            }],
            ..s
        };
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["ports"], json!([{"port": 5173, "process": "node"}]));
        assert_eq!(serde_json::from_value::<SessionInfo>(v).unwrap(), s);
        // The pid the agent matches listeners against is its own business.
        let s = SessionInfo { pid: Some(42), ..s };
        assert!(serde_json::to_value(&s).unwrap().get("pid").is_none());
        let grant = TunnelGrant {
            id: "ab".repeat(16),
            expires_in: 30,
        };
        let v = serde_json::to_value(&grant).unwrap();
        assert_eq!(serde_json::from_value::<TunnelGrant>(v).unwrap(), grant);
        let req: TunnelRequest =
            serde_json::from_value(json!({"machine": "m", "port": 5173})).unwrap();
        assert_eq!(req.session_id, None);
        assert!(!req.any_port);
    }

    #[test]
    fn open_tunnel_requires_tunnel_capability() {
        assert_eq!(capability::TUNNEL, "tunnel");
        assert_eq!(capability::TUNNEL_ANY_PORT, "tunnel_any_port");
        assert_eq!(server_capability::TUNNEL, "tunnel");
        let cmd = Command::OpenTunnel {
            id: "t1".into(),
            port: 5173,
            any_port: false,
        };
        assert_eq!(cmd.capability(), Some("tunnel"));
        let v = serde_json::to_value(&cmd).unwrap();
        assert_eq!(v["kind"], "open_tunnel");
        assert_eq!(v["port"], 5173);
        assert_eq!(serde_json::from_value::<Command>(v).unwrap(), cmd);
        // Asking for any port still only needs `tunnel`: the agent decides with its own config.
        let any = Command::OpenTunnel {
            id: "t2".into(),
            port: 9,
            any_port: true,
        };
        assert_eq!(any.capability(), Some("tunnel"));
        let old: Command =
            serde_json::from_value(json!({"kind": "open_tunnel", "id": "t", "port": 1})).unwrap();
        assert!(matches!(
            old,
            Command::OpenTunnel {
                any_port: false,
                ..
            }
        ));
    }

    #[test]
    fn open_attach_round_trips_and_needs_attach_capability() {
        assert_eq!(capability::ATTACH, "attach");
        let cmd = Command::OpenAttach { id: "a1".into() };
        assert_eq!(cmd.capability(), Some("attach"));
        let v = serde_json::to_value(&cmd).unwrap();
        assert_eq!(v, json!({"kind": "open_attach", "id": "a1"}));
        assert_eq!(serde_json::from_value::<Command>(v).unwrap(), cmd);
        let req: AttachRequest = serde_json::from_value(json!({"machine": "mini-1"})).unwrap();
        assert_eq!(req.machine, "mini-1");
    }

    #[test]
    fn old_session_json_has_no_ports() {
        let s: SessionInfo =
            serde_json::from_value(json!({"session_id": "s", "state": "working"})).unwrap();
        assert!(s.ports.is_empty());
        assert_eq!(s.pid, None);
        assert!(s.extra.is_empty());
    }

    #[test]
    fn fetch_upload_needs_the_uploads_capability_and_round_trips() {
        let cmd = Command::FetchUpload {
            upload_id: "u1".into(),
            session_id: "s".into(),
            name: "clip.mp4".into(),
            size: 42,
            sha256: "ab".repeat(32),
        };
        let v = serde_json::to_value(&cmd).unwrap();
        assert_eq!(v["kind"], "fetch_upload");
        assert_eq!(cmd.capability(), Some(capability::UPLOADS));
        assert_eq!(serde_json::from_value::<Command>(v).unwrap(), cmd);
        // A result's path is left out when there is none, so older servers see the same JSON.
        assert!(serde_json::to_value(CommandResult::default())
            .unwrap()
            .get("path")
            .is_none());
        let r = CommandResult {
            ok: true,
            path: Some(".pooltime-uploads/clip.mp4".into()),
            ..Default::default()
        };
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["path"], ".pooltime-uploads/clip.mp4");
        assert_eq!(serde_json::from_value::<CommandResult>(v).unwrap(), r);
    }

    #[test]
    fn retired_commands_decode_to_a_refusal_not_a_parse_failure() {
        // What an older server sends for fleet_fetch and fleet_show_app.
        for v in [
            serde_json::json!({"kind": "action_fetch", "action_id": "a1", "path": "/srv/x"}),
            serde_json::json!({"kind": "action_receive", "action_id": "a1", "upload_id": "u1",
                "name": "x", "size": 1, "sha256": "ab", "to": "/Users/me/git/app"}),
            serde_json::json!({"kind": "action_send", "action_id": "a1", "path": "app.apk"}),
            serde_json::json!({"kind": "show_app", "action_id": "a1", "upload_id": "u1",
                "size": 1, "sha256": "ab"}),
        ] {
            let c: Command = serde_json::from_value(v.clone()).unwrap();
            assert_eq!(c, Command::Retired, "{v}");
            assert_eq!(c.capability(), None);
        }
        // An older agent's answer with the removed fields still decodes.
        let r: CommandResult = serde_json::from_value(serde_json::json!({
            "ok": true,
            "action_file": {"upload_id": "u1", "name": "x", "size": 1, "sha256": "ab"},
            "show_app": {"package": "com.example.app", "device": "emulator-5554"},
        }))
        .unwrap();
        assert!(r.ok);
        for name in capability::RETIRED {
            assert!(name.starts_with("actions."), "{name}");
        }
    }

    #[test]
    fn upload_status_round_trips_and_leaves_out_what_is_unset() {
        let st = UploadStatus {
            upload_id: "u1".into(),
            name: "clip.mp4".into(),
            size: UPLOAD_CHUNK_BYTES + 1,
            sha256: "00".repeat(32),
            mime: "video/mp4".into(),
            chunk_size: UPLOAD_CHUNK_BYTES,
            chunks: 2,
            received: vec![1],
            state: UploadState::Receiving,
            path: None,
            error: None,
        };
        let v = serde_json::to_value(&st).unwrap();
        assert_eq!(v["state"], "receiving");
        assert!(v.get("path").is_none() && v.get("error").is_none());
        assert_eq!(serde_json::from_value::<UploadStatus>(v).unwrap(), st);
        assert_eq!(MAX_UPLOAD_BYTES, 100 << 20);
        assert_eq!(UPLOAD_CHUNK_BYTES, 4 << 20);
    }

    #[test]
    fn client_refs_are_plain() {
        assert!(valid_client_ref("v3f2a-12"));
        assert!(valid_client_ref("a_b"));
        for bad in ["", "a b", "a/b", "../x", &"a".repeat(65)] {
            assert!(!valid_client_ref(bad), "{bad:?}");
        }
    }

    fn peer_entry() -> PeerEntry {
        PeerEntry {
            profile: "default".into(),
            session_id: "sess-1".into(),
            job_id: "job-1".into(),
            name: "api".into(),
            status: "busy".into(),
            kind: "interactive".into(),
            cwd: "/Users/me/proj".into(),
            started_at: Some(1_700_000_000_000),
        }
    }

    #[test]
    fn peer_commands_round_trip() {
        let peers = Command::Peers {
            rev: "r1".into(),
            peers: vec![RemotePeer {
                machine: "mini-1".into(),
                entry: peer_entry(),
            }],
        };
        let deliver = Command::PeerDeliver {
            profile: "default".into(),
            to_session: "sess-2".into(),
            from_machine: "laptop".into(),
            from_session: "sess-1".into(),
            from_name: "api".into(),
            hop: 1,
            line: "{\"type\":\"user\"}".into(),
            wakes: false,
        };
        // Left out when not set, as an older server sends it and an older agent knows it.
        assert!(!serde_json::to_string(&deliver).unwrap().contains("wakes"));
        let mut wakes = deliver.clone();
        if let Command::PeerDeliver { wakes, .. } = &mut wakes {
            *wakes = true;
        }
        for cmd in [peers, deliver, wakes] {
            let v = serde_json::to_value(&cmd).unwrap();
            assert_eq!(serde_json::from_value::<Command>(v).unwrap(), cmd);
        }
    }

    #[test]
    fn peer_commands_need_the_peers_capability() {
        let peers = Command::Peers {
            rev: String::new(),
            peers: Vec::new(),
        };
        let deliver = Command::PeerDeliver {
            profile: String::new(),
            to_session: String::new(),
            from_machine: String::new(),
            from_session: String::new(),
            from_name: String::new(),
            hop: 0,
            line: String::new(),
            wakes: false,
        };
        assert_eq!(peers.capability(), Some(capability::PEERS));
        assert_eq!(deliver.capability(), Some(capability::PEERS));
    }

    #[test]
    fn older_report_without_peers_parses() {
        let r: MachineReport = serde_json::from_value(json!({"machine": "mini-1"})).unwrap();
        assert!(r.peers.is_empty());
        assert_eq!(r.peers_rev, None);
        // Left out when empty, so an older server sees no new fields.
        let v = serde_json::to_value(&r).unwrap();
        assert!(v.get("peers").is_none() && v.get("peers_rev").is_none());
        let s: SessionInfo = serde_json::from_value(json!({"session_id": "s"})).unwrap();
        assert_eq!(s.turn_origin, None);
        assert!(serde_json::to_value(&s)
            .unwrap()
            .get("turn_origin")
            .is_none());
    }

    #[test]
    fn remote_peer_flattens_entry() {
        let p = RemotePeer {
            machine: "mini-1".into(),
            entry: peer_entry(),
        };
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["machine"], "mini-1");
        assert_eq!(v["session_id"], "sess-1");
        assert!(v.get("entry").is_none());
        assert_eq!(serde_json::from_value::<RemotePeer>(v).unwrap(), p);
    }

    #[test]
    fn set_model_round_trips_and_needs_session_model() {
        let cmd = Command::SetModel {
            session_id: "s1".into(),
            model: Some("sonnet".into()),
            effort: None,
        };
        let v = serde_json::to_value(&cmd).unwrap();
        assert_eq!(
            v,
            json!({"kind": "set_model", "session_id": "s1", "model": "sonnet"})
        );
        assert_eq!(serde_json::from_value::<Command>(v).unwrap(), cmd);
        assert_eq!(cmd.capability(), Some(capability::SESSION_MODEL));
        let dispatch: Command = serde_json::from_value(json!({
            "kind": "dispatch", "repo": "app", "name": "n", "prompt": "p",
            "profile": "work", "effort": "high"
        }))
        .unwrap();
        assert_eq!(dispatch.capability(), Some(capability::SESSION_MODEL));
        assert!(valid_effort("xhigh") && valid_effort("default") && !valid_effort("ultracode"));
    }

    #[test]
    fn model_info_leaves_out_what_is_unknown_and_older_rows_have_none() {
        let info = ModelInfo {
            model: Some("claude-opus-5-5".into()),
            pending: Some(PendingModel {
                effort: Some("low".into()),
                since: 5,
                ..PendingModel::default()
            }),
            ..ModelInfo::default()
        };
        assert_eq!(
            serde_json::to_value(&info).unwrap(),
            json!({"model": "claude-opus-5-5", "pending": {"effort": "low", "since": 5}})
        );
        let row: SessionInfo = serde_json::from_value(json!({"session_id": "s"})).unwrap();
        assert_eq!(row.model_info, None);
        assert!(serde_json::to_value(&row)
            .unwrap()
            .get("model_info")
            .is_none());
    }
}
