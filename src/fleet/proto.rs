//! Wire types shared by the fleet server, agents and views (JSON, snake_case).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 1;

/// Header every fleet request carries, with the protocol version as value.
pub const VERSION_HEADER: &str = "x-pooltime-fleet";

/// Header a server that tracks acked commands sets on its `GET commands` answers. Without it
/// (an older server) commands are handed out once and never again, so an agent need not dedup.
pub const ACKS_HEADER: &str = "x-pooltime-fleet-acks";

/// Where a machine sends its Claude Code's inference for the pool the server runs in:
/// `<INFERENCE_PATH>/v1/messages` and so on (machine tokens and client keys only). See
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
    /// Reports that the user picked a session's model or effort ([`super::ModelInfo::picked`]).
    pub const PICKS: &str = "picks";
    /// Respawns sessions on the installed Claude Code ([`super::Command::Respawn`]) and reports
    /// [`super::SessionInfo::claude`].
    pub const RESPAWN: &str = "respawn";
    /// Removes a session only while it is finished ([`super::Command::RemoveFinished`]).
    pub const REMOVE_FINISHED: &str = "remove_finished";
    /// Takes an answer to each question of a dialog ([`super::Command::Answer`]) where Claude
    /// Code's hook waits beside it ([`super::SessionInfo::dialog_hook`]); listed while the agent
    /// listens for the hooks.
    pub const DIALOG_ANSWERS: &str = "dialog_answers";
    /// Compares what the owner was shown with the dialog's own words before it answers that
    /// ([`super::Command::Answer`]'s `shown`); listed with [`DIALOG_ANSWERS`].
    pub const SHOWN_ANSWERS: &str = "shown_answers";
    /// Takes an answer to what a session asked in its last message ([`super::Command::ReplyAfter`]).
    pub const REPLY_AFTER: &str = "reply_after";
    /// Says in a peek with `shown` what the session's last message asks
    /// ([`pooltime_plugin::Peek::wrote`]).
    pub const PEEK_WROTE: &str = "peek_wrote";
    /// Closes a question dialog as no longer needed ([`super::Command::CloseDialog`]); listed with
    /// [`DIALOG_ANSWERS`].
    pub const CLOSE_DIALOGS: &str = "close_dialogs";
    /// Sends what the owner types in the sessions that the server names
    /// ([`super::ReportAnswer::words`]).
    pub const OWNER_WORDS: &str = "owner_words";
    /// Asks GitHub about a project's open pull requests ([`super::Command::Pulls`]).
    pub const PULLS: &str = "pulls";
    /// Runs the checks of an assistant's list: says how each link stands ([`super::Pulls::links`]), and
    /// runs a script that the owner approved ([`super::Command::RunCheck`]).
    pub const LIST_CHECKS: &str = "list_checks";
    /// Has a model read a script that waits for its owner's yes ([`super::Command::ReadScript`]).
    pub const SCRIPT_READS: &str = "script_reads";
    /// Starts a session that can only read ([`super::Command::Dispatch`]'s `read_only`), makes one so and
    /// lets it work ([`super::Command::ReadOnly`]), reports [`super::SessionInfo::read_only`], and says what
    /// GitHub has of a project ([`super::Command::Scan`]): what setting up an assistant takes.
    pub const ASSISTANTS: &str = "assistants";
    /// Says before an assistant is started what it would find and what is missing
    /// ([`super::Command::SetupCheck`]), and does what the owner was told then
    /// ([`super::Command::Dispatch`]'s `prepare`).
    pub const ASSISTANT_CHECK: &str = "assistant_check";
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
    /// Names older agents list for what was removed: `fleet_fetch` and `fleet_show_app`, now that
    /// `pooltime ssh` (scp, rsync, `ssh <machine> adb …`) does both, and the model runs of the
    /// server's Assistant. Never reuse them: an older agent or server still lists or looks for them.
    pub const RETIRED: [&str; 9] = [
        "actions.fetch",
        "actions.receive",
        "actions.send",
        "actions.show_app",
        "judge",
        "judge_facts",
        "judge_earlier",
        "judge_dialog",
        "summarise",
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
    /// How quickly the machine starts a program; `None` from older agents and until measured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub starts: Option<Starts>,
}

/// How a machine responds, told by starting a program that does nothing a few times. The load doesn't
/// say it: that counts whatever is ready to run at one moment, and is high on machines nobody waits for.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Starts {
    /// Whoever uses the machine waits for it.
    pub slow: bool,
    /// Programs started a second, in round numbers; only when they are many.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub per_sec: Option<u32>,
    /// The project that starts most of them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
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
    /// Plugins no machine knows the marketplace of. The same on every machine, so the view says
    /// them once.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lost_plugins: Vec<LostPlugin>,
}

/// A plugin that can't be installed: nothing says where its marketplace is.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(default)]
pub struct LostPlugin {
    /// `plugin@marketplace`
    pub id: String,
    /// The repo whose settings turn it on, by its folder's name; `None`: the profile's do.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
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

/// What GitHub says of a project, in one call ([`Command::Pulls`]). Without any text from there.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pulls {
    pub open: Vec<OpenPull>,
    /// `open` is all of them.
    pub all: bool,
    /// Which of the links asked about are closed or merged.
    pub over: Vec<String>,
    /// When the project's latest release came out, in Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub released_at: Option<u64>,
    /// How each of the links asked about stands. `None` from agents without
    /// [`capability::LIST_CHECKS`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub links: Option<BTreeMap<String, Linked>>,
}

/// How a pull request or an issue stands.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Linked {
    /// It is a pull request, whatever its address says.
    pub pull: bool,
    /// `open`, `merged` or `closed`; empty when it can't be seen.
    pub state: String,
    /// For a pull request, the checks of its last commit: `green`, `red`, `running` or `none`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub checks: String,
    /// For a merged one that this was asked about: the newest release of its project, if it is in there;
    /// empty when that could not be told.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
}

/// What an approved script said ([`Command::RunCheck`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckSaid {
    /// The run it answers for.
    pub run: String,
    /// SHA-256 of what was run.
    pub digest: String,
    /// `passed`, `not yet` or `unknown`.
    pub said: String,
    pub why: String,
}

/// What a model said of a script ([`Command::ReadScript`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScriptRead {
    /// The run it answers for.
    pub run: String,
    /// SHA-256 of what was read.
    pub digest: String,
    /// [`crate::fleet::list::reading::Answer`]; null when it answered in another form.
    pub answer: serde_json::Value,
}

/// An open pull request.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenPull {
    pub number: u64,
    /// When somebody last did something on it, no bot (Unix ms).
    pub moved_at: u64,
    pub draft: bool,
    /// Its branch, where that is in the project itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

/// A plan that waits to be approved.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenPlan {
    /// The id of its call.
    pub id: String,
    /// What it says, with credentials masked.
    pub text: String,
    /// `text` is only its start.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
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
    /// When its owner last wrote in the session itself, a message or an answer in a question dialog (Unix
    /// milliseconds, by the clock of its machine). `None` from older agents, and when they never did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_wrote_at: Option<u64>,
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
    /// It has no tool that runs or changes anything, from its last start on or from its next (agents with
    /// [`capability::ASSISTANTS`]).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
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
    /// The plan it waits to have approved, where a hook waits beside that: a [`Command::Reply`] that
    /// names it approves it with a plain yes, and sends it back with anything else. `None` where only
    /// the session itself takes an answer, and from an older agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<OpenPlan>,
    /// The board of questions the session published for its owner. `None`: it has none, or an
    /// older agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub board: Option<SessionBoard>,
    /// The question dialog it waits at, by the id of its call, where its transcript shows exactly
    /// one open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dialog: Option<String>,
    /// The process that had that dialog open is gone (Claude Code ends one that did nothing for an
    /// hour, a machine restarts): no answer can go into it any more, and the session has to ask again.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dialog_ended: bool,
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
    /// Its tag is left out as it waits for its owner, whose it is as long as its assistant is paused:
    /// news for them, also where it waited before. The server's to say: what an agent reports here is
    /// ignored.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub handed_over: bool,
    /// It waits for its owner, tagged or not, as its assistant is paused or no longer looks after it: news
    /// for them, also where it waited before. Within the server only.
    #[serde(skip)]
    pub own_again: bool,
    /// Whether it set a schedule or wake-up that it hasn't cancelled (one that fired already may
    /// count), also while it sleeps, when its `activity` can't tell. `None`: not known, or an older
    /// agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled: Option<bool>,
    /// How often its conversation was compacted, as its present transcript has it: one that went on in a
    /// new file may have been more often. 0 from an older agent.
    #[serde(skip_serializing_if = "none_yet")]
    pub compacted: u32,
    /// When it last was, in Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compacted_at: Option<u64>,
    /// When its repeating schedule is to run next, counted from what it wrote last (Unix ms): one long past
    /// is a run that didn't happen, whatever kept it. `None`: it has none, or an older agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runs_at: Option<u64>,
    /// What it is for: the request on an assistant's list that names it. The server's to say: what an
    /// agent reports here is ignored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job: Option<Job>,
    /// An assistant looks after it, or it is that assistant: its owner hears of what it waits for in the
    /// one alert for all that is open there, so it sends none itself. The server's to say: what an agent
    /// reports here is ignored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alerts_with: Option<AlertsWith>,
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

fn none_yet(n: &u32) -> bool {
    *n == 0
}

/// What a session is for ([`SessionInfo::job`]).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    /// The list, by its id.
    pub list: String,
    /// The request on it: `R12`.
    pub request: String,
    /// Its title.
    pub title: String,
}

/// Whose alert tells of what a session waits for ([`SessionInfo::alerts_with`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertsWith {
    /// The assistant's list, by its id.
    pub list: String,
    /// The assistant's session.
    pub session: String,
    /// It waits for something now that only its owner can settle, which is among what is open there; or it
    /// is the assistant, and a question of its list is open.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub waits: bool,
    /// Since when that session waits for it (Unix ms). `None`: nobody saw it begin.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<u64>,
}

/// Without the title: what is on a list is never logged.
impl std::fmt::Debug for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Job({} of {})", self.request, self.list)
    }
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
            read_only: false,
            activity: None,
            client_ref: None,
            profile: None,
            profile_label: None,
            attach_cmd: None,
            ports: Vec::new(),
            moving: None,
            moved_from: None,
            turn_origin: None,
            user_wrote_at: None,
            folder_bytes: None,
            cleaned: None,
            model_info: None,
            claude: None,
            automated: None,
            dialog_hook: None,
            prompt_hooks: Vec::new(),
            plan: None,
            board: None,
            dialog: None,
            dialog_ended: false,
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
            handed_over: false,
            own_again: false,
            scheduled: None,
            compacted: 0,
            compacted_at: None,
            runs_at: None,
            job: None,
            alerts_with: None,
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
    /// Its shell has ended ([`ShellWait::ended`]), and no other that waits runs: "For you" asks for it
    /// no more. It may be started again, so what is open or on its way for it stands.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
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
    /// When the user last picked its model or effort themselves (unix ms), in the session or in a
    /// view, while that stands. Older agents leave it out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picked: Option<u64>,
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
    /// How far its local time is from UTC, in seconds. `None` from older agents.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub utc_offset: Option<i32>,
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
    /// What came of its last restart, while that is worth a look. `None` otherwise, and from older
    /// agents.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restart: Option<RestartResult>,
}

/// What a machine's last restart came to for the sessions it cut off.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RestartResult {
    /// When the machine was back (Unix ms).
    pub at: u64,
    /// The machine itself went down; false: it stayed up, and only its sessions' processes ended.
    pub rebooted: bool,
    /// For how long it was down, in ms, where that is known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub down_ms: Option<u64>,
    /// How many sessions resumed, and how many are still to.
    pub resumed: u32,
    pub to_come: u32,
    /// Those with nothing to go on with: idle, finished or stopped.
    pub others: u32,
    /// Those that did not, and won't by themselves.
    pub failed: Vec<NotResumed>,
}

/// A session that did not resume after a restart.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotResumed {
    pub session_id: String,
    pub name: String,
    /// What it was at: `in a turn`.
    pub was: String,
    /// `its folder is gone`
    pub why: String,
    /// What its user can do: `remove it`. `None`: nothing from a view, which doesn't list it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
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
    /// Whether its sessions take messages from any other one, rather than hold some for the owner to
    /// accept. `None`: an agent that doesn't say, or a missing profile.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub takes_messages: Option<bool>,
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
    /// [`MachineReport::restart`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart: Option<RestartResult>,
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

/// The session a request to the fleet's MCP server comes from, as `pooltime agent mcp header` found
/// it. Left out where it found none, and by older agents.
pub const SESSION_HEADER: &str = "x-pooltime-session";

/// Who passes on the words that a view's token sends, where it isn't the owner at a view: `command`
/// (`pooltime view reply` and `start`, which scripts and tests run) or `plugin`. An assistant's list
/// takes none of the first for the owner's.
pub const PASSED_ON_HEADER: &str = "x-pooltime-passed-on";

/// Capability names a server lists in [`Snapshot::server_capabilities`].
pub mod server_capability {
    /// Keeps copies of the pictures of a list's questions
    /// (`GET /fleet/v1/lists/{id}/questions/{question}/pictures/{picture}`).
    pub const QUESTION_PICTURES: &str = "question_pictures";
    /// Keeps the automated tag of sessions ([`SessionInfo::automated`],
    /// `POST /fleet/v1/sessions/{id}/automated`).
    pub const AUTOMATED: &str = "automated";
    /// Keeps one order for pinned sessions across machines ([`SessionInfo::pin_order`] is a
    /// place in it): two pins on different machines can swap.
    pub const PIN_ORDER: &str = "pin_order";
    /// Forwards a dispatch's `profile` to the agent (an older server drops it, and the
    /// session would start in the machine's default profile).
    pub const PROFILES: &str = "profiles";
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
    /// Takes `shown` with a reply's `answers`: they go into the dialog that has those very words, or
    /// nowhere, on machines with [`super::capability::SHOWN_ANSWERS`].
    pub const REPLY_AS_SHOWN: &str = "reply_as_shown";
    /// Takes `after` with a reply's `answers`: they go to the session while the message they answer is
    /// its last one, or nowhere, on machines with [`super::capability::REPLY_AFTER`].
    pub const REPLY_AFTER: &str = "reply_after";
    /// Passes [`pooltime_plugin::Peek::wrote`] on from machines with
    /// [`super::capability::PEEK_WROTE`] (an older server drops it).
    pub const PEEK_WROTE: &str = "peek_wrote";
    /// Pairs port tunnels (`/fleet/v1/tunnels`).
    pub const TUNNEL: &str = "tunnel";
    /// Pushes one alert for what waits at an assistant, and has the phone app say that it is open on its
    /// screen (`POST /fleet/v1/presence` with `app`): only those alerts wait for that. Not without push. An older server takes it for a view, and holds back all.
    pub const APP_PRESENCE: &str = "app_presence";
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
    /// Keeps assistants' lists (`/fleet/v1/lists`).
    pub const LISTS: &str = "lists";
    /// Says the state of each request of a list and how many there are of each, and takes the owner's press
    /// on one that is finished (`POST /fleet/v1/lists/{id}/requests/{R5}/close`).
    pub const LIST_STATES: &str = "list_states";
    /// Says before an assistant is started what is missing (`POST /fleet/v1/assistants/check`), and how
    /// far the set-up of each list is (`GET /fleet/v1/lists`).
    pub const ASSISTANT_CHECK: &str = "assistant_check";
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
/// On an answer the broker passes on from the MCP server itself, whatever it says: not the fleet
/// server's, nor a proxy's in front of it.
pub const MCP_UPSTREAM_HEADER: &str = "x-pooltime-mcp-upstream";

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

/// Whether `c` shows nothing itself, or only a blank that isn't a space.
pub(crate) fn hides(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{061C}' | '\u{180E}' | '\u{200B}'..='\u{200F}'
        | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}'
        | '\u{115F}' | '\u{1160}' | '\u{2800}' | '\u{3164}' | '\u{FFA0}'
        | '\u{E0000}'..='\u{E01EF}')
}

/// What the server tells a machine's agent in the body of `POST report`'s answer. An older agent
/// ignores the body.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReportAnswer {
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
    /// The machine's sessions whose owner's words an assistant's list wants
    /// ([`crate::fleet::words`]). Left out by older servers, and while there is no list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<crate::fleet::words::Wanted>,
}

/// Where a machine in the server's own network reaches it without its name (and the proxy
/// behind that): `direct` in the answer to `GET /fleet/v1/whoami` ([`super::route`]). Left out by
/// older servers and by one that only its own host reaches.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DirectPath {
    /// `192.0.2.10:3470`; empty when the server can't tell right now.
    pub addrs: Vec<String>,
    /// SHA-256 of the server's own certificate (lowercase hex), the only one to accept there.
    pub cert: String,
    /// Requests may go there (`[fleet] direct`); else it is only for telling whether the
    /// server's name leads outside.
    #[serde(rename = "use")]
    pub on: bool,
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

/// How an agent's words begin for a session that can't be started, as its folder is gone and there is no
/// other for it. Nothing was sent, and the same again would be refused until somebody makes the folder.
pub const FOLDER_GONE: &str = "its folder is gone";

/// An agent's refusal of a [`Command::Reply`] for a question dialog that is not in the transcript: the
/// text would close it with only the first of its questions answered, and no hook waits beside it that
/// takes each answer. Nothing was sent.
pub const ONLY_THERE: &str = "these questions can only be answered in the session now";

/// An agent's refusal of a [`Command::Reply`] for a plan that no hook waits beside: Claude Code would
/// queue the words behind it. Nothing was sent.
pub const PLAN_ONLY_THERE: &str = "this plan can only be answered in the session now";

/// How an agent's answer begins to a command it was running when it stopped: it may have run.
pub const INTERRUPTED: &str = "it was interrupted";

/// An agent's refusal of a [`Command::Reply`] whose dialog is not the one that is open: nothing was
/// sent.
pub const MOVED_ON: &str = "the session has moved on: that dialog is not the one open there";

/// An agent's refusal of a [`Command::Reply`] to a session that stands at a permission prompt: the
/// words could count as its answer. Nothing was sent. The server knows by its last words that this
/// passes.
pub const AT_PROMPT: &str =
    "the session waits at a permission prompt or another dialog, and words \
                             could count as the answer: try again when it is answered";

/// An agent's refusals of a [`Command::Answer`]; nothing went to the session but for
/// [`ANSWER_UNSURE`]. No hook waits for the dialog, which is open: it takes one text.
pub const NO_HOOK: &str = "no hook waits for that dialog";
/// The session is stopped for a move: it runs on another machine next, without its dialog.
pub const STOPPED_FOR_MOVE: &str = "the session takes no answer while it moves";
/// The dialog was answered (or cancelled) in the session, or by an earlier answer.
pub const ANSWERED_FIRST: &str = "that dialog was answered already";
/// How the error begins for answers that don't fit the dialog; what is wrong follows.
pub const BAD_ANSWER: &str = "the answer does not fit the dialog";
/// How the error begins when the dialog doesn't ask what the owner was shown, or they left a question
/// of it unanswered; what is wrong follows.
pub const NOT_AS_SHOWN: &str = "the dialog is not as it was shown";
/// The hook took it, and the session did not go on in time: it may have the answer.
pub const ANSWER_UNSURE: &str = "the session did not confirm the answer";
/// An agent's refusals of a [`Command::CloseDialog`], besides those above. Somebody has the session open,
/// or nobody can tell: they may be answering.
pub const MAY_BE_ANSWERED: &str = "somebody may have that session open";
/// The hook beside the dialog is of a pooltime that can't close one.
pub const OLD_HOOK: &str = "the hook beside that dialog can't close it";

/// How long after a try whose end nobody knows it counts as one that may have arrived, where nobody can
/// find out.
pub const GIVE_UP_MS: u64 = 10 * 60 * 1000;

/// An agent's refusal of a [`Command::ReplyAfter`] that passes: the session is at something, though
/// nothing came in after the message. Nothing was sent, now or by a try before.
pub const NOT_NOW: &str = "the session is at something: try again when it is done";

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
        /// It gets no tool that runs or changes anything ([`crate::fleet::claude::read_only`]). Only sent
        /// to agents listing [`capability::ASSISTANTS`]: another would start one that can do all.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        read_only: bool,
        /// What the owner was told that a start of an assistant does first. Only with `read_only`, and only
        /// sent to agents listing [`capability::ASSISTANT_CHECK`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prepare: Option<Prepare>,
    },
    /// Stop the session and see to it that it can only read from its next start on (`on`), or let it
    /// work again and start it, with `say` as its next message.
    ReadOnly {
        session_id: String,
        on: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        say: Option<String>,
    },
    /// Say what starting an assistant in `repo` (as the machine calls it; empty: it has none) would find
    /// here ([`SetupFound`]). Changes nothing.
    SetupCheck {
        repo: String,
        /// `owner/repo` on GitHub.
        project: String,
        profile: String,
    },
    /// Say what GitHub has of `project` that tells how work gets done there ([`Scan`]), with the
    /// machine's own sign-in or that of `profile`.
    Scan {
        project: String,
        #[serde(default)]
        profile: String,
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
    /// Send `text` to the session as the user's next message. Refused with [`AT_PROMPT`] when a
    /// permission prompt is open right before it goes.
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
        /// What the owner had before them when they answered. The dialog has to ask just that, with
        /// each of its questions answered, or it is refused with [`NOT_AS_SHOWN`]; and they go only
        /// through the hook, never as a text. With a `send_id`, and only to agents listing
        /// [`capability::SHOWN_ANSWERS`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shown: Option<Vec<super::dialog::Shown>>,
    },
    /// The owner's answer to what the session asked in its text, as their own next message there: only
    /// while the message with that question is the session's last and it waits for them. Never queued,
    /// and never for a session that has stopped. The agent makes the message. Refused with
    /// [`NOT_AS_SHOWN`], [`MOVED_ON`], [`ANSWERED_FIRST`] and [`NOT_NOW`], each only once it is sure that
    /// nothing arrived, and with [`ANSWER_UNSURE`]. Only sent for the owner's own views, to agents
    /// listing [`capability::REPLY_AFTER`].
    ReplyAfter {
        session_id: String,
        after: super::after::After,
        answer: super::dialog::DialogAnswer,
        /// As a [`Command::Reply`]'s.
        send_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tried_ms_ago: Option<u64>,
    },
    /// Close the open question dialog `dialog` (the id of its call) as no longer needed, for the
    /// reason `why`: the session goes on and reads that nobody answered. Only through the hook that
    /// waits beside it. Refused with [`MOVED_ON`], [`ANSWERED_FIRST`], [`NO_HOOK`], [`OLD_HOOK`],
    /// [`MAY_BE_ANSWERED`] or [`STOPPED_FOR_MOVE`]. Only for the assistant of the session's project, to
    /// agents listing [`capability::CLOSE_DIALOGS`].
    CloseDialog {
        session_id: String,
        dialog: String,
        why: String,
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
    /// Ask GitHub, with one call, for the open pull requests of `project` (`owner/repo`), its latest
    /// release, and whether `links` (pull requests and issues of any project) are closed.
    Pulls {
        project: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        links: Vec<String>,
        /// Those of `links` for which it is also asked whether they are in their project's newest
        /// release; agents without [`capability::LIST_CHECKS`] ignore it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        released: Vec<String>,
        /// The profile whose GitHub sign-in is used where the machine has none.
        profile: String,
    },
    /// Run a script that the owner approved for a check of an assistant's list, in the checkout of
    /// `project`, and answer what it says ([`CheckSaid`]).
    RunCheck {
        /// Names this one run; the answer repeats it.
        run: String,
        /// `owner/repo`, or a folder in it.
        project: String,
        /// The profile whose GitHub sign-in the script gets.
        profile: String,
        script: String,
        /// SHA-256 of `script`, as the owner approved it. Anything else isn't run.
        digest: String,
        /// The request (`R12`) and what it links: handed over as they are, never as a part of the script.
        request: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        links: Vec<String>,
    },
    /// Have a model read `script`, which nobody approved yet and which is not run
    /// ([`crate::fleet::agent::reads`]), and answer what it said ([`ScriptRead`]).
    ReadScript {
        /// Names this one run; the answer repeats it.
        run: String,
        /// The profile whose Claude Code asks.
        profile: String,
        script: String,
        /// SHA-256 of `script`.
        digest: String,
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
    /// The model runs an older server's Assistant asks for (`judge`, `compare`, `summarise`): answered
    /// with an error saying that it was removed (never sent).
    #[serde(alias = "judge", alias = "compare", alias = "summarise")]
    RetiredJob,
    #[serde(other)]
    Unsupported,
}

impl Command {
    /// Capability an agent must list to receive this command; `None` for `Retired`,
    /// `RetiredJob` and `Unsupported`.
    pub fn capability(&self) -> Option<&'static str> {
        match self {
            // Agents that list it can hold a session to reading too.
            Command::Dispatch {
                prepare: Some(_), ..
            }
            | Command::SetupCheck { .. } => Some(capability::ASSISTANT_CHECK),
            // Before all others: an agent without it would start a session that can do everything.
            Command::Dispatch {
                read_only: true, ..
            } => Some(capability::ASSISTANTS),
            Command::ReadOnly { .. } | Command::Scan { .. } => Some(capability::ASSISTANTS),
            // Then this one: agents that take it are newer than every other dispatch capability, and an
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
            Command::Answer { shown: Some(_), .. } => Some(capability::SHOWN_ANSWERS),
            Command::Answer { .. } => Some(capability::DIALOG_ANSWERS),
            Command::ReplyAfter { .. } => Some(capability::REPLY_AFTER),
            Command::CloseDialog { .. } => Some(capability::CLOSE_DIALOGS),
            Command::Prompts { .. } | Command::AnswerPrompt { .. } => {
                Some(capability::PROMPT_ANSWERS)
            }
            Command::Pulls { .. } => Some(capability::PULLS),
            Command::RunCheck { .. } => Some(capability::LIST_CHECKS),
            Command::ReadScript { .. } => Some(capability::SCRIPT_READS),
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
            Command::Retired | Command::RetiredJob | Command::Unsupported => None,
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

/// What the owner was told that the start of an assistant does on its machine, and said yes to.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prepare {
    /// Claude Code trusts this folder from then on, as [`SetupFound::untrusted`] named it. Nothing starts
    /// when the repository is another folder by now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trust: Option<String>,
    /// pooltime's plugin is added to the profile.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub plugin: bool,
}

/// What a machine has of what an assistant needs there.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SetupFound {
    /// Claude Code there can call the fleet server's tools: not where its certificate is pinned.
    pub reaches: bool,
    /// The machine is a fleet of its own (`pooltime assistant` made it one): the port its tools go through.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alone: Option<u16>,
    /// The repository's folder, when Claude Code doesn't trust it yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub untrusted: Option<String>,
    /// pooltime's plugin is in the profile.
    pub plugin: bool,
    pub github: Github,
}

/// Whether a machine can ask GitHub about a project.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Github {
    Seen,
    /// `gh` isn't there, or not signed in.
    SignedOut,
    /// It is signed in, as somebody who can't see the project, or there is none of that name.
    NotSeen,
    /// It gave no answer.
    #[default]
    #[serde(other)]
    Unknown,
}

/// What GitHub has of a project, for the assistant that is set up for it. What others wrote there (titles,
/// the start of an issue) is in it, for that session alone.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Scan {
    /// The main branch, and whether its rules ask for reviews or checks (`None`: not told).
    pub branch: String,
    pub reviews: Option<u64>,
    pub checks: Vec<String>,
    /// How pull requests may be merged: `squash`, `merge`, `rebase`.
    pub merges: Vec<String>,
    /// The last merged ones, the newest first.
    pub merged: Vec<ScanItem>,
    /// Open pull requests and issues, those that something was done on last first, and how many there are.
    pub pulls: Vec<ScanItem>,
    pub pulls_all: u64,
    pub issues: Vec<ScanItem>,
    pub issues_all: u64,
    pub releases: Vec<ScanRelease>,
}

/// A pull request or issue in a [`Scan`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScanItem {
    pub number: u64,
    pub title: String,
    /// The start of its text, for an open one.
    pub text: String,
    pub labels: Vec<String>,
    /// Unix milliseconds.
    pub opened_at: u64,
    /// When it was merged, or something was last done on it.
    pub at: u64,
    /// For a pull request: `green`, `red`, `running` or `none`, its reviews, and its draft state.
    pub checks: String,
    pub reviews: u64,
    pub draft: bool,
    /// How many commits came after it was opened.
    pub later_commits: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScanRelease {
    pub name: String,
    pub at: u64,
    pub prerelease: bool,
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
    /// [`Command::Scan`]'s answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scan: Option<Scan>,
    /// [`Command::SetupCheck`]'s answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setup: Option<SetupFound>,
    /// [`Command::Peek`]'s answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peek: Option<pooltime_plugin::Peek>,
    /// [`Command::Prompts`]'s answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompts: Option<Vec<PermissionPrompt>>,
    /// [`Command::Pulls`]'s answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pulls: Option<Pulls>,
    /// [`Command::RunCheck`]'s answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<CheckSaid>,
    /// [`Command::ReadScript`]'s answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read: Option<ScriptRead>,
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
            restart: None,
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
            utc_offset: Some(-12_600),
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
                starts: Some(Starts {
                    slow: true,
                    per_sec: Some(620),
                    project: Some("app".into()),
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
                read_only: false,
                prepare: None,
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
            read_only: false,
            prepare: None,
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
            read_only: false,
            prepare: None,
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
            read_only: false,
            prepare: None,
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
            read_only: false,
            prepare: None,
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
            read_only: false,
            prepare: None,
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
                takes_messages: None,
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

    /// An older server's Assistant asks for its model runs with these, and hashes with a `salt`; an
    /// older agent may answer with what they gave.
    #[test]
    fn the_old_assistants_jobs_decode_to_a_refusal_and_its_fields_are_passed_over() {
        for v in [
            json!({"kind": "judge", "session_id": "s1", "stall": "offer", "rules": "- Merge.",
                "care": "normal", "timeout_secs": 600, "named": true, "marks": [{"at": 1}],
                "examples": [{"question": "q"}], "earlier": "Merge it?"}),
            json!({"kind": "compare", "session_id": "s1", "question": "q", "owner_text": "a",
                "would_text": "b", "model": "sonnet"}),
            json!({"kind": "summarise", "profile": "default", "project": "acme/shop",
                "input": {"open": []}}),
        ] {
            let c: Command = serde_json::from_value(v.clone()).unwrap();
            assert_eq!(c, Command::RetiredJob, "{v}");
            assert_eq!(c.capability(), None);
        }
        let peek = json!({"kind": "peek", "session_id": "s1", "shown": true, "salt": "0a1b"});
        assert_eq!(
            serde_json::from_value::<Command>(peek).unwrap(),
            Command::Peek {
                session_id: "s1".into(),
                tools: None,
                shown: true,
            }
        );
        let r: CommandResult = serde_json::from_value(json!({
            "ok": true,
            "judge": {"stall": "offer", "verdict": "hold"},
            "compare": {"matched": true, "reason": "same"},
            "summary": {"overall": "Built."},
            "peek": {"session_id": "s1", "transcript": true,
                "owner_said": {"text": "go on", "at": 5, "lines": ["0a1b"]},
                "typed_before": [{"text": "", "at": 4, "lines": ["1a1b"]}]},
        }))
        .unwrap();
        assert_eq!(r.peek.unwrap().owner_said.unwrap().text, "go on");
        let snap: Snapshot = serde_json::from_value(json!({
            "machines": [], "sessions": [], "server_capabilities": ["assistant"],
            "assistant": {"version": 3, "needs_you": 2, "levels": {"s1": "shadow"}},
        }))
        .unwrap();
        assert_eq!(snap.server_capabilities, ["assistant"]);
        // Nothing of it is sent any more.
        assert_eq!(
            serde_json::to_value(ReportAnswer::default()).unwrap(),
            json!({})
        );
        assert!(serde_json::to_value(snap)
            .unwrap()
            .get("assistant")
            .is_none());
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
            let job = name.starts_with("judge") || name == "summarise";
            assert!(name.starts_with("actions.") || job, "{name}");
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

    /// The view offers to keep a session by it: it has to get there.
    #[test]
    fn a_session_handed_over_says_so_on_the_wire() {
        let info = SessionInfo {
            handed_over: true,
            ..Default::default()
        };
        let sent = serde_json::to_value(&info).unwrap();
        assert_eq!(sent["handed_over"], true);
        let got: SessionInfo = serde_json::from_value(sent).unwrap();
        assert!(got.handed_over);
        // Left out, and read as not, where it isn't.
        let sent = serde_json::to_value(SessionInfo::default()).unwrap();
        assert!(sent.get("handed_over").is_none());
        let got: SessionInfo = serde_json::from_value(sent).unwrap();
        assert!(!got.handed_over);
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
